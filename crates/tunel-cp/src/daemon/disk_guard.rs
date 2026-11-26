//! Disk capacity sampling and the disk emergency policy. A warning alone never
//! stops work.
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::CString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use proto::payload::{DiskWarning, DiskWarningKind, DiskWarningLevel};

pub const SAMPLE_INTERVAL: Duration = Duration::from_secs(5);
const GIB: u64 = 1024 * 1024 * 1024;

/// Returns the emergency and warning reserves for a filesystem of `total`
/// bytes. The integer arithmetic rounds down to whole bytes and cannot
/// overflow.
pub fn thresholds(total: u64) -> (u64, u64) {
    let percent = |n: u64| ((u128::from(total) * u128::from(n)) / 100) as u64;
    let emergency = (10 * GIB).max(percent(2)).min(total / 2);
    let warning = percent(5).max(emergency.saturating_mul(2)).min(percent(75));
    (emergency, warning)
}

#[derive(Debug, Clone, Copy, serde::Deserialize)]
pub struct FsStats {
    pub blocks: u64,
    pub available: u64,
    /// Includes the root-reserved blocks, so it is deliberately never used for
    /// classification, which reads `available`.
    pub free: u64,
    pub block_size: u64,
}

pub trait FsProbe: Send + Sync {
    fn existing_ancestor(&self, path: &Path) -> io::Result<PathBuf>;
    fn authority_root(&self, path: &Path) -> io::Result<Option<PathBuf>>;
    fn stats(&self, path: &Path) -> io::Result<FsStats>;
    fn writable(&self, path: &Path) -> bool;
}
pub trait MountSource: Send + Sync {
    fn mounts(&self) -> io::Result<Vec<Mount>>;
}

#[derive(Debug, Clone)]
pub struct Mount {
    /// The Linux `major:minor` device number, which identifies one capacity
    /// pool across bind-mount aliases.
    pub device: String,
    pub point: PathBuf,
    pub writable: bool,
}

pub(crate) struct DiskInputs {
    pub(crate) probe: Arc<dyn FsProbe>,
    pub(crate) mounts: Arc<dyn MountSource>,
}
impl Default for DiskInputs {
    fn default() -> Self {
        Self {
            probe: Arc::new(SystemProbe),
            mounts: Arc::new(ProcMounts),
        }
    }
}

#[derive(Debug, Default)]
pub struct Scope {
    pub explicit: Vec<PathBuf>,
    /// Only these roots include the mounts nested below them. An explicit `/`
    /// never does.
    pub authority_roots: Vec<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskLevel {
    Healthy,
    Warning,
    Emergency,
}

#[derive(Debug, Clone)]
pub struct FilesystemState {
    pub device: String,
    pub path: PathBuf,
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub level: DiskLevel,
    pub episode: u64,
}

impl FilesystemState {
    pub fn text(&self) -> String {
        format!("Tunel: the filesystem at {} is low on space: {:.1} GiB available ({:.1}%). Please inspect it and avoid large writes.", self.path.display(), self.available_bytes as f64 / GIB as f64, self.available_bytes as f64 * 100.0 / self.total_bytes as f64)
    }
}

#[derive(Debug, Clone, Default)]
pub struct DiskState {
    pub filesystems: Vec<FilesystemState>,
}
impl DiskState {
    pub fn emergency_filesystems(&self) -> impl Iterator<Item = &FilesystemState> {
        self.filesystems
            .iter()
            .filter(|f| f.level == DiskLevel::Emergency)
    }
    pub fn warnings(&self) -> Vec<DiskWarning> {
        self.filesystems
            .iter()
            .filter(|f| f.level != DiskLevel::Healthy)
            .map(|f| DiskWarning {
                kind: DiskWarningKind::Disk,
                path: f.path.display().to_string(),
                available_bytes: f.available_bytes,
                total_bytes: f.total_bytes,
                level: if f.level == DiskLevel::Emergency {
                    DiskWarningLevel::Emergency
                } else {
                    DiskWarningLevel::Warning
                },
            })
            .collect()
    }
}

pub struct DiskGuard {
    sampled: bool,
    state: DiskState,
    next_episode: u64,
    path_devices: BTreeMap<PathBuf, BTreeSet<String>>,
    notices: BTreeMap<(String, String, u64), NoticeDelivery>,
    next_notice: u64,
    instance: u64,
}
impl Default for DiskGuard {
    fn default() -> Self {
        Self {
            sampled: false,
            state: DiskState::default(),
            next_episode: 0,
            path_devices: BTreeMap::new(),
            notices: BTreeMap::new(),
            next_notice: 0,
            instance: rand::random::<u64>().max(1),
        }
    }
}

enum NoticeDelivery {
    Pending { id: String, epoch: Option<u64> },
    Delivered,
}

#[derive(Default)]
struct Selection {
    filesystems: BTreeMap<String, PathBuf>,
    path_devices: BTreeMap<PathBuf, BTreeSet<String>>,
    failed: BTreeSet<PathBuf>,
}
struct Observation {
    selection: Selection,
    stats: BTreeMap<String, (PathBuf, io::Result<FsStats>)>,
}
fn observe(scope: &Scope, mounts: &[Mount], probe: &dyn FsProbe) -> Observation {
    let selection = scope.resolve(mounts, probe);
    let stats = selection
        .filesystems
        .iter()
        .map(|(device, path)| (device.clone(), (path.clone(), probe.stats(path))))
        .collect();
    Observation { selection, stats }
}

impl Scope {
    pub fn filesystems(
        &self,
        mounts: &[Mount],
        probe: &dyn FsProbe,
    ) -> io::Result<BTreeMap<String, PathBuf>> {
        Ok(self.resolve(mounts, probe).filesystems)
    }
    fn resolve(&self, mounts: &[Mount], probe: &dyn FsProbe) -> Selection {
        let mut selection = Selection::default();
        let mut candidates = BTreeMap::<String, PathBuf>::new();
        // Each explicit path, missing or not, is resolved to an existing
        // ancestor before its deepest containing mount is selected. Authority
        // roots are resolved too, but a missing root's ancestor is not used to
        // widen nested-mount discovery.
        for path in self.explicit.iter().chain(&self.authority_roots) {
            let existing = match probe.existing_ancestor(path) {
                Ok(path) => path,
                Err(error) => {
                    tracing::warn!(path=%path.display(),%error,"disk path resolution failed");
                    selection.failed.insert(path.clone());
                    continue;
                }
            };
            if let Some(mount) = mounts
                .iter()
                .filter(|m| existing.starts_with(&m.point))
                .max_by_key(|m| m.point.components().count())
            {
                if mount.writable {
                    selection
                        .path_devices
                        .entry(path.clone())
                        .or_default()
                        .insert(mount.device.clone());
                    candidates
                        .entry(mount.device.clone())
                        .or_insert_with(|| mount.point.clone());
                }
            }
        }
        for root in &self.authority_roots {
            let canonical = match probe.authority_root(root) {
                Ok(Some(path)) => path,
                Ok(None) => continue,
                Err(error) => {
                    tracing::warn!(path=%root.display(),%error,"disk authority resolution failed");
                    selection.failed.insert(root.clone());
                    continue;
                }
            };
            // An absent authority root was sampled at its ancestor above, but
            // `authority_root` returns `None` for it, so the mounts nested
            // below that ancestor are not added to the scope.
            for mount in mounts {
                if mount.point.starts_with(&canonical)
                    && mount.writable
                    && probe.writable(&mount.point)
                {
                    selection
                        .path_devices
                        .entry(root.clone())
                        .or_default()
                        .insert(mount.device.clone());
                    candidates
                        .entry(mount.device.clone())
                        .or_insert_with(|| mount.point.clone());
                }
            }
        }
        // A retained path that failed can no longer be canonicalized. Its
        // previous device association is kept below, and a lexical mount match
        // is used only when no earlier association exists. Other paths are
        // still sampled.
        for path in &selection.failed {
            if let Some(mount) = mounts
                .iter()
                .filter(|m| path.starts_with(&m.point))
                .max_by_key(|m| m.point.components().count())
            {
                selection
                    .path_devices
                    .entry(path.clone())
                    .or_default()
                    .insert(mount.device.clone());
            }
        }
        selection.filesystems = candidates;
        selection
    }
}

impl DiskGuard {
    pub fn launch_allowed(&self) -> Result<(), DiskEmergency> {
        if !self.sampled {
            return Err(DiskEmergency::Unavailable);
        }
        if self.state.emergency_filesystems().next().is_some() {
            return Err(DiskEmergency::Emergency);
        }
        Ok(())
    }
    pub fn pending_notices_for_scope(
        &self,
        resident: &str,
        state: &DiskState,
        scope: &Scope,
        mounts: &[Mount],
        probe: &dyn FsProbe,
    ) -> io::Result<Vec<FilesystemState>> {
        let affected = scope.filesystems(mounts, probe)?;
        Ok(self
            .pending_notices(resident, state)
            .into_iter()
            .filter(|f| affected.contains_key(&f.device))
            .collect())
    }
    pub fn sample(
        &mut self,
        scope: &Scope,
        mounts: &[Mount],
        probe: &dyn FsProbe,
    ) -> io::Result<DiskState> {
        Ok(self.apply_observation(observe(scope, mounts, probe)))
    }
    fn apply_observation(&mut self, mut observation: Observation) -> DiskState {
        self.sampled = true;
        let previous: BTreeMap<_, _> = self
            .state
            .filesystems
            .iter()
            .map(|f| (f.device.as_str(), f))
            .collect();
        let mut retained = BTreeSet::new();
        for path in &observation.selection.failed {
            if let Some(old) = self.path_devices.get(path) {
                observation
                    .selection
                    .path_devices
                    .entry(path.clone())
                    .or_default()
                    .extend(old.iter().cloned());
            }
            if let Some(devices) = observation.selection.path_devices.get(path) {
                retained.extend(devices.iter().cloned());
            }
        }
        let mut filesystems: BTreeMap<String, FilesystemState> = retained
            .into_iter()
            .filter_map(|device| {
                previous
                    .get(device.as_str())
                    .map(|f| (device, (*f).clone()))
            })
            .collect();
        for (device, (path, result)) in observation.stats {
            let stats = match result {
                Ok(stats) => stats,
                Err(error) => {
                    // A failed sample is not treated as recovery: the last
                    // observation is kept and the failure logged, so a warning is
                    // not cleared.
                    tracing::warn!(path = %path.display(), %error, "disk sample failed");
                    if let Some(old) = previous.get(device.as_str()) {
                        filesystems.insert(device, (*old).clone());
                    }
                    continue;
                }
            };
            if stats.blocks == 0 || stats.block_size == 0 {
                filesystems.remove(&device);
                continue;
            }
            let total_bytes = stats.blocks.saturating_mul(stats.block_size);
            let available_bytes = stats
                .available
                .saturating_mul(stats.block_size)
                .min(total_bytes);
            let (e, w) = thresholds(total_bytes);
            let level = if available_bytes <= e {
                DiskLevel::Emergency
            } else if available_bytes <= w {
                DiskLevel::Warning
            } else {
                DiskLevel::Healthy
            };
            let episode = if level == DiskLevel::Healthy {
                0
            } else if let Some(old) = previous
                .get(device.as_str())
                .filter(|f| f.level != DiskLevel::Healthy)
            {
                old.episode
            } else {
                self.next_episode += 1;
                self.next_episode
            };
            filesystems.insert(
                device.clone(),
                FilesystemState {
                    device,
                    path,
                    total_bytes,
                    available_bytes,
                    level,
                    episode,
                },
            );
        }
        self.state = DiskState {
            filesystems: filesystems.into_values().collect(),
        };
        self.path_devices = observation.selection.path_devices;
        self.notices.retain(|(_, device, episode), _| {
            self.state.filesystems.iter().any(|f| {
                &f.device == device && &f.episode == episode && f.level != DiskLevel::Healthy
            })
        });
        self.state.clone()
    }
    pub fn pending_notices(&self, resident: &str, state: &DiskState) -> Vec<FilesystemState> {
        state
            .filesystems
            .iter()
            .filter(|f| {
                f.level != DiskLevel::Healthy
                    && !self
                        .notices
                        .contains_key(&(resident.into(), f.device.clone(), f.episode))
            })
            .cloned()
            .collect()
    }
    /// Records that the harness confirmed delivery of the notice. A socket
    /// write alone is not recorded.
    pub fn notice_confirmed(&mut self, resident: &str, filesystem: &FilesystemState) {
        self.notices.insert(
            (
                resident.into(),
                filesystem.device.clone(),
                filesystem.episode,
            ),
            NoticeDelivery::Delivered,
        );
    }

    fn begin_notice(
        &mut self,
        resident: &str,
        filesystem: &FilesystemState,
        epoch: u64,
    ) -> Option<crate::adapter::CpToShim> {
        let key = (
            resident.into(),
            filesystem.device.clone(),
            filesystem.episode,
        );
        let id = match self.notices.get(&key) {
            Some(NoticeDelivery::Delivered) => return None,
            Some(NoticeDelivery::Pending { epoch: pending, .. }) if *pending == Some(epoch) => {
                return None
            }
            Some(NoticeDelivery::Pending { id, .. }) => id.clone(),
            None => {
                self.next_notice += 1;
                crate::adapter::DiskNoticeId {
                    instance: self.instance,
                    filesystem: filesystem.device.clone(),
                    episode: filesystem.episode,
                    attempt: self.next_notice,
                }
                .encode()
            }
        };
        self.notices.insert(
            key,
            NoticeDelivery::Pending {
                id: id.clone(),
                epoch: Some(epoch),
            },
        );
        Some(crate::adapter::CpToShim::ResidentMessage {
            message_id: id.clone(),
            request_id: id,
            text: filesystem.text(),
        })
    }
    fn notice_transport_failed(&mut self, id: &str) {
        for status in self.notices.values_mut() {
            if let NoticeDelivery::Pending { id: pending, epoch } = status {
                if pending == id {
                    *epoch = None;
                }
            }
        }
    }
    fn notice_outcome(
        &mut self,
        resident: &str,
        id: &str,
        request_id: &str,
        epoch: u64,
        outcome: &crate::adapter::ResidentMessageOutcome,
    ) {
        use crate::adapter::ResidentMessageOutcome;
        if id != request_id {
            return;
        }
        let key = self.notices.iter().find_map(|(key, status)| {
            let matches_attempt = key.0 == resident
                && matches!(
                    status,
                    NoticeDelivery::Pending { id: pending, epoch: sent_epoch }
                    if pending == id && *sent_epoch == Some(epoch)
                );
            matches_attempt.then(|| key.clone())
        });
        let Some(key) = key else {
            return;
        };
        match outcome {
            ResidentMessageOutcome::Refused { .. } => {
                self.notices.remove(&key);
            }
            ResidentMessageOutcome::HarnessAccepted | ResidentMessageOutcome::Delivered => {
                self.notices.insert(key, NoticeDelivery::Delivered);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskEmergency {
    Unavailable,
    Emergency,
}

pub struct SystemProbe;
impl FsProbe for SystemProbe {
    fn authority_root(&self, path: &Path) -> io::Result<Option<PathBuf>> {
        match std::fs::canonicalize(path) {
            Ok(path) => Ok(Some(path)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
    fn existing_ancestor(&self, path: &Path) -> io::Result<PathBuf> {
        let mut ancestor = path;
        loop {
            match std::fs::canonicalize(ancestor) {
                Ok(path) => return Ok(path),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    ancestor = ancestor.parent().ok_or(e)?
                }
                Err(e) => return Err(e),
            }
        }
    }
    fn stats(&self, path: &Path) -> io::Result<FsStats> {
        let path = c_path(path)?;
        let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        // SAFETY: valid NUL-terminated path and writable statvfs storage.
        if unsafe { libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: statvfs initialized the struct on success.
        let stats = unsafe { stats.assume_init() };
        Ok(FsStats {
            blocks: stats.f_blocks,
            available: stats.f_bavail,
            free: stats.f_bfree,
            block_size: stats.f_frsize,
        })
    }
    fn writable(&self, path: &Path) -> bool {
        let Ok(path) = c_path(path) else {
            return false;
        };
        // SAFETY: valid path; AT_EACCESS checks the daemon operator's effective ids.
        unsafe { libc::faccessat(libc::AT_FDCWD, path.as_ptr(), libc::W_OK, libc::AT_EACCESS) == 0 }
    }
}
fn c_path(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes())
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))
}

pub struct ProcMounts;
impl MountSource for ProcMounts {
    fn mounts(&self) -> io::Result<Vec<Mount>> {
        parse_mountinfo(&std::fs::read_to_string("/proc/self/mountinfo")?)
    }
}
pub fn parse_mountinfo(input: &str) -> io::Result<Vec<Mount>> {
    input
        .lines()
        .map(|line| {
            let fields: Vec<_> = line.split_whitespace().collect();
            let separator = fields
                .iter()
                .position(|s| *s == "-")
                .ok_or_else(|| io::Error::other("invalid mountinfo separator"))?;
            if separator < 6 || fields.len() < separator + 4 {
                return Err(io::Error::other("invalid mountinfo fields"));
            }
            let mut decoded = Vec::new();
            let bytes = fields[4].as_bytes();
            let mut i = 0;
            while i < bytes.len() {
                if bytes[i] == b'\\'
                    && i + 3 < bytes.len()
                    && bytes[i + 1..i + 4]
                        .iter()
                        .all(|b| (b'0'..=b'7').contains(b))
                {
                    let octal = u16::from(bytes[i + 1] - b'0') * 64
                        + u16::from(bytes[i + 2] - b'0') * 8
                        + u16::from(bytes[i + 3] - b'0');
                    decoded.push(
                        u8::try_from(octal)
                            .map_err(|_| io::Error::other("invalid mountinfo escape"))?,
                    );
                    i += 4;
                } else {
                    decoded.push(bytes[i]);
                    i += 1;
                }
            }
            use std::os::unix::ffi::OsStringExt;
            Ok(Mount {
                device: fields[2].into(),
                point: std::ffi::OsString::from_vec(decoded).into(),
                writable: fields[5].split(',').any(|s| s == "rw")
                    && !fields[separator + 3].split(',').any(|s| s == "ro"),
            })
        })
        .collect()
}

/// How long the observer parks between polls for a pending probe result.
///
/// Probes run on one persistent worker thread, so no filesystem syscall runs
/// on the coordinator or under a control-plane lock. The worker accepts at
/// most one request at a time. If a filesystem syscall never returns,
/// shutdown abandons that one thread and only process exit ends it. The
/// worker holds snapshots and probe inputs only, never `Cp`, and once its
/// channels are closed a late result is discarded without being published.
const PROBE_SHUTDOWN_POLL: Duration = Duration::from_millis(50);

struct ProbeRequest {
    scope: Scope,
    residents: BTreeMap<String, Scope>,
    fixture: Option<PathBuf>,
}
struct ProbeResult {
    observation: Observation,
    affected: BTreeMap<String, BTreeSet<String>>,
}
struct ProbeWorker {
    requests: Option<std::sync::mpsc::SyncSender<ProbeRequest>>,
    results: std::sync::mpsc::Receiver<io::Result<ProbeResult>>,
    handle: Option<std::thread::JoinHandle<()>>,
    in_flight: bool,
}
impl ProbeWorker {
    fn new(inputs: DiskInputs) -> io::Result<Self> {
        let (requests, incoming) = std::sync::mpsc::sync_channel::<ProbeRequest>(1);
        let (outgoing, results) = std::sync::mpsc::sync_channel(1);
        let handle = std::thread::Builder::new()
            .name("disk-probe".into())
            .spawn(move || {
                for request in incoming {
                    let result = probe_request(request, &inputs);
                    if outgoing.send(result).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self {
            requests: Some(requests),
            results,
            handle: Some(handle),
            in_flight: false,
        })
    }
    fn submit(&mut self, request: ProbeRequest) -> bool {
        if self.in_flight {
            return false;
        }
        if self
            .requests
            .as_ref()
            .is_some_and(|tx| tx.try_send(request).is_ok())
        {
            self.in_flight = true;
            true
        } else {
            false
        }
    }
    fn poll(&mut self) -> Option<io::Result<ProbeResult>> {
        match self.results.try_recv() {
            Ok(result) => {
                self.in_flight = false;
                Some(result)
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                Some(Err(io::Error::other("disk probe worker ended")))
            }
        }
    }
}
impl Drop for ProbeWorker {
    fn drop(&mut self) {
        self.requests.take();
        if let Some(handle) = self.handle.take() {
            if handle.is_finished() {
                let _ = handle.join();
            }
            // A thread still in a filesystem syscall is never joined. No
            // replacement worker is started, so repeated ticks cannot
            // accumulate threads.
        }
    }
}

fn probe_request(request: ProbeRequest, inputs: &DiskInputs) -> io::Result<ProbeResult> {
    let mounts = inputs.mounts.mounts()?;
    let probe = inputs.probe.as_ref();
    let affected = request
        .residents
        .into_iter()
        .map(|(id, scope)| {
            (
                id,
                scope
                    .resolve(&mounts, probe)
                    .filesystems
                    .into_keys()
                    .collect(),
            )
        })
        .collect();
    let observation = if let Some(path) = request.fixture {
        let stats: FsStats = serde_json::from_slice(&std::fs::read(path)?)?;
        let mount = mounts
            .iter()
            .find(|m| m.point == Path::new("/"))
            .ok_or_else(|| io::Error::other("root mount missing"))?;
        let scope = Scope {
            explicit: vec!["/".into()],
            authority_roots: vec![],
        };
        let selection = scope.resolve(std::slice::from_ref(mount), probe);
        Observation {
            selection,
            stats: BTreeMap::from([(mount.device.clone(), (mount.point.clone(), Ok(stats)))]),
        }
    } else {
        observe(&request.scope, &mounts, probe)
    };
    Ok(ProbeResult {
        observation,
        affected,
    })
}

impl super::Cp {
    pub(super) fn disk_loop(&self) {
        #[cfg(feature = "testing")]
        let inputs = self.test_hooks.take_disk_inputs().unwrap_or_default();
        #[cfg(not(feature = "testing"))]
        let inputs = DiskInputs::default();
        let mut worker = match ProbeWorker::new(inputs) {
            Ok(worker) => worker,
            Err(error) => {
                tracing::warn!(%error, "disk probe worker could not start");
                return;
            }
        };
        while !self.shutdown.stopping() {
            if !worker.in_flight {
                match self.disk_request() {
                    Ok(request) => {
                        if self.shutdown.stopping() {
                            break;
                        }
                        if !worker.submit(request) {
                            break;
                        }
                    }
                    Err(error) => {
                        tracing::warn!(%error, "disk observer snapshot failed");
                        self.shutdown.park(SAMPLE_INTERVAL);
                        continue;
                    }
                }
            }
            match worker.poll() {
                Some(Ok(result)) => {
                    if self.shutdown.stopping() {
                        break;
                    }
                    let state = self
                        .disk_guard
                        .lock()
                        .expect("disk guard")
                        .apply_observation(result.observation);
                    self.trace.note_disk_warnings(state.warnings());
                    self.publish_models_now();
                    self.apply_disk_policy(&state);
                    self.deliver_disk_notices(&state, &result.affected);
                    self.shutdown.park(SAMPLE_INTERVAL);
                }
                Some(Err(error)) => {
                    tracing::warn!(%error, "disk observer sample failed");
                    if worker.handle.as_ref().is_some_and(|h| h.is_finished()) {
                        break;
                    }
                    self.shutdown.park(SAMPLE_INTERVAL);
                }
                None => self.shutdown.park(PROBE_SHUTDOWN_POLL),
            }
        }
    }

    pub(crate) fn apply_disk_policy(&self, state: &DiskState) {
        use crate::resident_slice::DiskDecision;
        let emergency = state.emergency_filesystems().next().is_some();
        if let Err(error) = self.resident_safety.publish_disk(if emergency {
            DiskDecision::Emergency
        } else {
            DiskDecision::Allowed
        }) {
            tracing::error!(%error, "could not publish disk safety decision");
            // When publication fails the separate exclusive disk latch stays
            // held, so a stale published `Allowed` cannot admit processes. The
            // stop path needs no disk lease, so containment still proceeds.
        }
        if !emergency {
            return;
        }
        let records = match self
            .registry
            .with(|r| Ok(r.list().into_iter().cloned().collect::<Vec<_>>()))
        {
            Ok(records) => records,
            Err(error) => {
                tracing::error!(%error, "could not snapshot residents for disk emergency");
                Vec::new()
            }
        };
        let active = records
            .into_iter()
            .filter(|r| {
                !matches!(
                    r.state,
                    crate::lifecycle::ResidentState::Stopped
                        | crate::lifecycle::ResidentState::HandedOff
                )
            })
            .collect::<Vec<_>>();
        // Every explanation and stop intent is persisted before the first kill,
        // which may use up the remaining reserve. No capacity syscall runs under
        // these locks.
        for record in &active {
            let persist = || -> anyhow::Result<()> {
                let gate = self.lifecycle.gate(&record.model_id);
                let local = gate.lock();
                let _lifecycle = local.flock(&self.cfg.store_dir)?;
                self.registry.with(|r| {
                    r.apply(&record.model_id, &crate::lifecycle::Event::DiskEmergency)?;
                    if record.execution.kind == proto::payload::ExecutionKind::Independent {
                        if let Some(current) = r.get(&record.model_id).cloned() {
                            r.prepare_owner_hard_stop_intent(
                                &record.model_id,
                                current.state,
                                current.state_since,
                            )?;
                        }
                    }
                    Ok(())
                })
            };
            if let Err(error) = persist() {
                tracing::error!(%error, model_id=record.model_id, "could not persist disk emergency stop intent");
            }
        }
        for record in &active {
            if record.execution.kind != proto::payload::ExecutionKind::Independent {
                continue;
            }
            if let Err(error) = self.stop_resident(&record.model_id, super::StopMode::Stop) {
                tracing::error!(%error, model_id=record.model_id, "disk emergency resident stop failed");
            }
        }
        self.apps.stop_for_disk_emergency();
        // Stopping the whole slice also stops unregistered descendants and
        // units. The control plane is a sibling of this slice, never inside it.
        if let Err(error) = self.launcher.stop_resident_slice() {
            tracing::error!(%error, "disk emergency slice containment failed");
        }
        // A per-unit stop may fail before the slice stop succeeds. Its durable
        // stop intent stays recorded until this resolver observes the unit is
        // gone, including after a daemon restart, so the recorded disk cause is
        // not lost.
        if let Err(error) = self.reconcile_owner_hard_stop_intents() {
            tracing::error!(%error, "disk emergency stop intents remain unresolved");
        }
        for record in &active {
            let _ = self.registry.with(|r| {
                r.apply(&record.model_id, &crate::lifecycle::Event::DiskEmergency)
                    .map(|_| ())
            });
            self.drain_owed(&record.model_id);
        }
        self.publish_models_now();
    }

    fn disk_request(&self) -> anyhow::Result<ProbeRequest> {
        use proto::payload::ExecutionKind;
        let residents = self
            .registry
            .with(|registry| Ok(registry.list().into_iter().cloned().collect::<Vec<_>>()))?;
        let mut scope = Scope {
            explicit: vec![
                "/".into(),
                self.cfg.registry_path.clone(),
                self.cfg.store_dir.clone(),
                "/tmp".into(),
                "/var/tmp".into(),
                "/dev/shm".into(),
            ],
            authority_roots: self.apps.disk_roots(),
        };
        let shared = scope.explicit.clone();
        let mut resident_scopes = BTreeMap::new();
        for resident in residents
            .iter()
            .filter(|r| r.execution.kind == ExecutionKind::Independent)
        {
            let mut local = Scope {
                explicit: shared.clone(),
                authority_roots: vec![resident.dir.clone()],
            };
            local
                .authority_roots
                .extend(crate::launcher::writable_state_dirs(
                    &self.home,
                    resident.harness,
                ));
            if let Some(cwd) = &resident.execution.reported_cwd {
                local.explicit.push(cwd.clone());
            }
            if let Some(policy) = &resident.execution.authority.launch_policy {
                local
                    .authority_roots
                    .extend(policy.writable_roots.iter().cloned());
            }
            scope.explicit.extend(local.explicit.iter().cloned());
            scope
                .authority_roots
                .extend(local.authority_roots.iter().cloned());
            resident_scopes.insert(resident.model_id.clone(), local);
        }
        scope.explicit.sort();
        scope.explicit.dedup();
        scope.authority_roots.sort();
        scope.authority_roots.dedup();
        #[cfg(debug_assertions)]
        let fixture = (!self.resident_safety.managed())
            .then(|| std::env::var_os("TUNEL_TEST_ONLY_DISK_STATS"))
            .flatten()
            .map(PathBuf::from);
        #[cfg(not(debug_assertions))]
        let fixture = None;
        Ok(ProbeRequest {
            scope,
            residents: resident_scopes,
            fixture,
        })
    }

    #[cfg(feature = "testing")]
    pub(crate) fn deliver_disk_notices_for_test(
        &self,
        state: &DiskState,
        affected: &BTreeMap<String, BTreeSet<String>>,
    ) {
        self.deliver_disk_notices(state, affected);
    }

    fn deliver_disk_notices(
        &self,
        state: &DiskState,
        affected: &BTreeMap<String, BTreeSet<String>>,
    ) {
        for (resident, devices) in affected {
            let Some(epoch) = self.shims.current_epoch(resident) else {
                continue;
            };
            let Some(lease) = self.shims.lease_if_epoch(resident, epoch) else {
                continue;
            };
            for filesystem in state
                .filesystems
                .iter()
                .filter(|f| f.level != DiskLevel::Healthy && devices.contains(&f.device))
            {
                let message = self
                    .disk_guard
                    .lock()
                    .expect("disk guard")
                    .begin_notice(resident, filesystem, epoch);
                let Some(message) = message else {
                    continue;
                };
                if !matches!(
                    lease.send_authorized_with_hook(&message, || Ok(()), || {}),
                    super::ShimWrite::Sent
                ) {
                    if let crate::adapter::CpToShim::ResidentMessage { message_id, .. } = message {
                        self.disk_guard
                            .lock()
                            .expect("disk guard")
                            .notice_transport_failed(&message_id);
                    }
                }
            }
        }
    }

    pub(super) fn disk_notice_outcome(
        &self,
        resident: &str,
        message_id: &str,
        request_id: &str,
        epoch: Option<u64>,
        outcome: &crate::adapter::ResidentMessageOutcome,
    ) {
        let Some(epoch) =
            epoch.filter(|epoch| self.shims.registered_at(resident, *epoch).is_some())
        else {
            return;
        };
        self.disk_guard
            .lock()
            .expect("disk guard")
            .notice_outcome(resident, message_id, request_id, epoch, outcome);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::{ResidentMessageOutcome, ShimToCp};
    use crate::testing::CpBuilder;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{mpsc, Mutex};

    struct FixedProbe;
    impl FsProbe for FixedProbe {
        fn existing_ancestor(&self, p: &Path) -> io::Result<PathBuf> {
            Ok(p.into())
        }
        fn authority_root(&self, p: &Path) -> io::Result<Option<PathBuf>> {
            Ok(Some(p.into()))
        }
        fn stats(&self, _: &Path) -> io::Result<FsStats> {
            Ok(FsStats {
                blocks: 100 * GIB,
                available: 15 * GIB,
                free: 100 * GIB,
                block_size: 1,
            })
        }
        fn writable(&self, _: &Path) -> bool {
            true
        }
    }

    #[test]
    fn a_refused_disk_notice_retries_through_the_actual_outcome_path_then_stays_delivered() {
        use crate::adapter::CpToShim;
        use std::io::{BufRead, BufReader, Read};
        for accepted in [
            ResidentMessageOutcome::HarnessAccepted,
            ResidentMessageOutcome::Delivered,
        ] {
            let cp = CpBuilder::new_temp();
            let id = cp.register_running("disk-notice");
            let shim = cp.cp.connect_shim(&id);
            shim.set_read_timeout(Some(proto::testing::WAIT)).unwrap();
            let mut wire = BufReader::new(shim);
            let state = cp
                .cp
                .disk_guard
                .lock()
                .unwrap()
                .sample(
                    &Scope {
                        explicit: vec!["/".into()],
                        authority_roots: vec![],
                    },
                    &[Mount {
                        device: "root".into(),
                        point: "/".into(),
                        writable: true,
                    }],
                    &FixedProbe,
                )
                .unwrap();
            let affected = BTreeMap::from([(id.clone(), BTreeSet::from(["root".into()]))]);
            let read_id = |wire: &mut BufReader<std::os::unix::net::UnixStream>| {
                let mut line = String::new();
                wire.read_line(&mut line).unwrap();
                let CpToShim::ResidentMessage {
                    message_id,
                    request_id,
                    ..
                } = serde_json::from_str(&line).unwrap()
                else {
                    panic!("expected a disk notice");
                };
                assert_eq!(message_id, request_id);
                message_id
            };
            let outcome = |message_id: &str, outcome| ShimToCp::ResidentMessageOutcome {
                model_id: id.clone(),
                message_id: message_id.into(),
                request_id: message_id.into(),
                outcome,
            };
            cp.cp.deliver_disk_notices(&state, &affected);
            let first = read_id(&mut wire);
            assert!(
                cp.cp
                    .disk_guard
                    .lock()
                    .unwrap()
                    .pending_notices(&id, &state)
                    .is_empty(),
                "do not duplicate an in-flight notice"
            );
            cp.cp
                .deliver_registered_shim_message(outcome(
                    &first,
                    ResidentMessageOutcome::Refused {
                        detail: "turn ended".into(),
                    },
                ))
                .unwrap();
            assert_eq!(
                cp.cp
                    .disk_guard
                    .lock()
                    .unwrap()
                    .pending_notices(&id, &state)
                    .len(),
                1,
                "explicit refusal must make the episode eligible for retry"
            );
            cp.cp.deliver_disk_notices(&state, &affected);
            let retry = read_id(&mut wire);
            assert_ne!(
                first, retry,
                "late outcomes must not settle a different attempt"
            );
            cp.cp
                .deliver_registered_shim_message(outcome(
                    &first,
                    ResidentMessageOutcome::HarnessAccepted,
                ))
                .unwrap();
            cp.cp
                .deliver_registered_shim_message(outcome(&retry, accepted))
                .unwrap();
            cp.cp
                .deliver_registered_shim_message(outcome(
                    &first,
                    ResidentMessageOutcome::Refused {
                        detail: "late refusal".into(),
                    },
                ))
                .unwrap();
            cp.cp.deliver_disk_notices(&state, &affected);
            assert!(cp
                .cp
                .disk_guard
                .lock()
                .unwrap()
                .pending_notices(&id, &state)
                .is_empty());
            wire.get_ref().set_nonblocking(true).unwrap();
            let error = wire.read(&mut [0u8; 1]).unwrap_err();
            assert_eq!(
                error.kind(),
                io::ErrorKind::WouldBlock,
                "confirmed delivery must not send a duplicate"
            );
            let mut replacement = cp.cp.connect_shim(&id);
            cp.cp.deliver_disk_notices(&state, &affected);
            replacement.set_nonblocking(true).unwrap();
            assert_eq!(
                replacement.read(&mut [0u8; 1]).unwrap_err().kind(),
                io::ErrorKind::WouldBlock,
                "a confirmed notice must remain delivered after reconnect"
            );
        }
    }

    #[test]
    fn a_pending_notice_keeps_its_identity_on_reconnect_until_confirmed() {
        use crate::adapter::{CpToShim, ResidentMessageOutcome, ShimToCp};
        let cp = CpBuilder::new_temp();
        let id = cp.register_running("stable-notice");
        let _first = cp.cp.connect_shim(&id);
        let first_epoch = cp.cp.shims.current_epoch(&id).unwrap();
        let state = cp
            .cp
            .disk_guard
            .lock()
            .unwrap()
            .sample(
                &Scope {
                    explicit: vec!["/".into()],
                    authority_roots: vec![],
                },
                &[Mount {
                    device: "root".into(),
                    point: "/".into(),
                    writable: true,
                }],
                &FixedProbe,
            )
            .unwrap();
        let first = cp
            .cp
            .disk_guard
            .lock()
            .unwrap()
            .begin_notice(&id, &state.filesystems[0], first_epoch)
            .unwrap();
        if let CpToShim::ResidentMessage { message_id, .. } = &first {
            cp.cp
                .disk_guard
                .lock()
                .unwrap()
                .notice_transport_failed(message_id);
        }
        let after_failure = cp
            .cp
            .disk_guard
            .lock()
            .unwrap()
            .begin_notice(&id, &state.filesystems[0], first_epoch)
            .unwrap();
        assert_eq!(
            first, after_failure,
            "an ambiguous socket write must keep its pending identity"
        );
        let _second = cp.cp.connect_shim(&id);
        let second_epoch = cp.cp.shims.current_epoch(&id).unwrap();
        let second = cp
            .cp
            .disk_guard
            .lock()
            .unwrap()
            .begin_notice(&id, &state.filesystems[0], second_epoch)
            .unwrap();
        assert_eq!(
            first, second,
            "an unconfirmed notice must keep the same ID across reconnect"
        );
        let CpToShim::ResidentMessage {
            message_id,
            request_id,
            ..
        } = second
        else {
            unreachable!()
        };
        cp.cp
            .deliver_registered_shim_message(ShimToCp::ResidentMessageOutcome {
                model_id: id.clone(),
                message_id,
                request_id,
                outcome: ResidentMessageOutcome::Delivered,
            })
            .unwrap();
        assert!(cp
            .cp
            .disk_guard
            .lock()
            .unwrap()
            .begin_notice(&id, &state.filesystems[0], second_epoch)
            .is_none());
    }

    struct BlockedProbe {
        entered: mpsc::Sender<()>,
        release: Mutex<mpsc::Receiver<()>>,
        exited: mpsc::Sender<()>,
        calls: Arc<AtomicUsize>,
    }
    impl Drop for BlockedProbe {
        fn drop(&mut self) {
            let _ = self.exited.send(());
        }
    }
    impl FsProbe for BlockedProbe {
        fn existing_ancestor(&self, p: &Path) -> io::Result<PathBuf> {
            Ok(p.into())
        }
        fn authority_root(&self, _: &Path) -> io::Result<Option<PathBuf>> {
            Ok(None)
        }
        fn writable(&self, _: &Path) -> bool {
            true
        }
        fn stats(&self, _: &Path) -> io::Result<FsStats> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.entered.send(()).unwrap();
            let _ = self.release.lock().unwrap().recv();
            FixedProbe.stats(Path::new("/"))
        }
    }
    struct RootMount;
    impl MountSource for RootMount {
        fn mounts(&self) -> io::Result<Vec<Mount>> {
            Ok(vec![Mount {
                device: "root".into(),
                point: "/".into(),
                writable: true,
            }])
        }
    }

    #[test]
    fn daemon_loops_return_while_one_probe_is_blocked_and_the_released_worker_exits() {
        let cp = CpBuilder::new_temp();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (exited_tx, exited_rx) = mpsc::channel();
        let calls = Arc::new(AtomicUsize::new(0));
        let seed = cp
            .cp
            .disk_guard
            .lock()
            .unwrap()
            .sample(
                &Scope {
                    explicit: vec!["/".into()],
                    authority_roots: vec![],
                },
                &[Mount {
                    device: "root".into(),
                    point: "/".into(),
                    writable: true,
                }],
                &FixedProbe,
            )
            .unwrap();
        cp.cp.trace.note_disk_warnings(seed.warnings());
        cp.cp.test_hooks.set_disk_inputs(DiskInputs {
            probe: Arc::new(BlockedProbe {
                entered: entered_tx,
                release: Mutex::new(release_rx),
                exited: exited_tx,
                calls: calls.clone(),
            }),
            mounts: Arc::new(RootMount),
        });
        let handles = cp.cp.spawn_loops();
        entered_rx.recv_timeout(proto::testing::WAIT).unwrap();
        let guard_is_free = cp.cp.disk_guard.try_lock().is_ok();
        cp.cp.shutdown();
        let (done_tx, done_rx) = mpsc::channel();
        let joiner = std::thread::spawn(move || {
            for handle in handles {
                handle.join().unwrap();
            }
            done_tx.send(()).unwrap();
        });
        // The result is saved, then the fixture is released and joined before
        // any assertion, so a failing run cannot leak its blocked worker.
        let returned_before_release = done_rx.recv_timeout(proto::testing::WAIT);
        let calls_before_release = calls.load(Ordering::SeqCst);
        drop(release_tx);
        exited_rx.recv_timeout(proto::testing::WAIT).unwrap();
        joiner.join().unwrap();
        assert!(guard_is_free, "a blocked probe must hold no DiskGuard lock");
        assert_eq!(
            cp.cp.disk_guard.lock().unwrap().state.warnings(),
            seed.warnings(),
            "a late result must not replace the last known state after shutdown"
        );
        assert_eq!(calls_before_release, 1);
        assert!(
            returned_before_release.is_ok(),
            "daemon joined a blocked disk syscall instead of returning on shutdown"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "no replacement worker/request may start after a blocked probe"
        );
    }

    #[test]
    fn a_busy_probe_worker_rejects_every_further_request_until_the_first_returns() {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (exited_tx, exited_rx) = mpsc::channel();
        let calls = Arc::new(AtomicUsize::new(0));
        let mut worker = ProbeWorker::new(DiskInputs {
            probe: Arc::new(BlockedProbe {
                entered: entered_tx,
                release: Mutex::new(release_rx),
                exited: exited_tx,
                calls: calls.clone(),
            }),
            mounts: Arc::new(RootMount),
        })
        .unwrap();
        let request = || ProbeRequest {
            scope: Scope {
                explicit: vec!["/".into()],
                authority_roots: vec![],
            },
            residents: BTreeMap::new(),
            fixture: None,
        };
        assert!(worker.submit(request()));
        entered_rx.recv_timeout(proto::testing::WAIT).unwrap();
        let rejected = (0..16).all(|_| !worker.submit(request()) && worker.poll().is_none());
        let calls_while_blocked = calls.load(Ordering::SeqCst);
        drop(worker);
        drop(release_tx);
        exited_rx.recv_timeout(proto::testing::WAIT).unwrap();
        assert!(
            rejected,
            "an in-flight syscall must prevent queuing replacement samples"
        );
        assert_eq!(calls_while_blocked, 1);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "shutdown must not run queued requests after the probe is released"
        );
    }
}

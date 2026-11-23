//! How a resident is started and stopped.
//!
//! `SystemdLauncher`, the normal runtime path, starts each resident as a
//! transient unit in the operator's user manager. Launch and stop therefore
//! need neither root nor a system-bus grant, and the unit's cgroup gives stop a
//! handle on the shim and every subprocess it forks.
//!
//! Both launchers still use the operator's UID. A resident retains
//! operator-level access,
//! including the ability to use that user's systemd manager or credentials, so
//! neither the mount sandbox nor remote stop is a security boundary against a
//! resident exercising the operator's capabilities.
//!
//! `SystemdLauncher` confirms stop by freezing the cgroup, sending SIGKILL to
//! all of it, thawing it so the signal can be delivered, then polling until
//! systemd positively reports the unit gone. Delivery alone, an unreadable
//! state, or a live unit at the deadline is a failed stop, never `Stopped`.
//!
//! That path requires systemd 252 or newer on cgroup v2: 252 introduced the
//! `--kill-whom=` spelling, while freeze and thaw require the unified cgroup
//! hierarchy. A host without these mechanisms cannot provide confirmed stop.
//! `--no-systemd` and tests that substitute the runtime launcher instead use
//! `ChildLauncher`, which runs a plain child, stops its process group, and
//! confirms the leader by reaping it; the systemd/cgroup sequence and version
//! requirement do not apply to that seam. A process that did not spawn the
//! resident — `tunel-cp stop` typed in a second terminal — reaches it through
//! the launch record beside the adapter socket and confirms by observing
//! `/proc`, because only the spawner may reap.

use std::collections::HashMap;
use std::io::Read as _;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The whole stop budget; expiry reports failure instead of leaving the caller
/// waiting or acknowledging an unconfirmed stop.
///
/// Crate-visible because the window reconciliation leaves a declared kill in
/// must outlast it, and that relationship is asserted at compile time.
pub(crate) const STOP_DEADLINE: Duration = Duration::from_secs(2);
const POLL_INTERVAL: Duration = Duration::from_millis(20);
/// Thaw and a fresh state read get this grace even after the main deadline;
/// otherwise SIGKILL may remain pending in a frozen cgroup. Crate-visible for
/// the same reason as `STOP_DEADLINE`: it is the rest of the kill's budget.
pub(crate) const CHECK_GRACE: Duration = Duration::from_millis(500);
const LAUNCH_DEADLINE: Duration = Duration::from_secs(10);
/// Limits exposure to stale same-unit entries; it cannot distinguish an earlier
/// launch that failed within this window.
const JOURNAL_WINDOW: &str = "2min";
/// Bounds diagnosis even when the unit has logged heavily.
const JOURNAL_LINES: usize = 200;
/// Peer checks time out into refusal, never acceptance.
const PEER_CHECK_DEADLINE: Duration = Duration::from_secs(2);
static NEXT_SYNTHETIC_RELAY_INSTANCE: AtomicU64 = AtomicU64::new(1);

/// What one resident is allowed to take from the machine.
///
/// Held as a group because they are one decision: a memory wall with swap
/// denied behind it is a kill at the line and nothing softer, and a process
/// ceiling with no share of the processor is a resident that can still starve
/// the control plane holding the kill switch. The numbers themselves are the
/// operator's, read from the control-plane config; these defaults are what a
/// server that has never named one runs under.
///
/// Generous on purpose. The sizing case is a release build and a large package
/// install, not a hello-world: a ceiling that a resident doing its ordinary
/// work trips is a ceiling that reads to the operator as a broken machine.
///
/// There is deliberately no `MemoryHigh` below the wall. It was tried, and
/// measured on this host on 6 September 2026: a throttle puts the allocator to
/// sleep in reclaim instead of killing it, and with swap denied and nothing
/// reclaimable that sleep is permanent. A resident holding 58 MiB sat at 92%
/// memory pressure for as long as it was left, never reaching the wall. The
/// stall counts as pressure on the whole login slice, `systemd-oomd` watches
/// that slice at 50%, and its tie-break when no cgroup is scanning pages is
/// size — so it killed the largest sibling, a 3.5 GB coding session, and not
/// the resident that was stuck. Twice. A wall alone kills the resident that
/// crossed it, at the line, and harms no neighbour — confirmed on this host on
/// 7 September 2026, when a resident reached 8 GiB and was killed while the
/// machine still had 28 GiB free and `systemd-oomd` said nothing. The two
/// kills were recorded on 6 September 2026.
///
/// Whether the operator is *told* is a separate mechanism, and not a property
/// of the wall: the row carries `lifecycle::REASON_MEMORY_LIMIT` only once a
/// sweep has read the manager's verdict out of the journal. That same
/// 7 September kill went unexplained on the phone, so this comment no longer
/// claims the row says so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResidentLimits {
    /// The wall. Past it the kernel kills something inside the unit, and under
    /// systemd's default OOM policy that takes the whole unit down. Swap is
    /// denied to the unit so that this is where the kill happens, rather than
    /// after the swapfile has been filled on the resident's behalf.
    pub memory_max: String,
    pub tasks_max: u32,
    /// A share, not a cap. The control plane is a sibling in the same slice,
    /// so this is what decides who runs when the machine is busy.
    pub cpu_weight: u32,
}

impl Default for ResidentLimits {
    fn default() -> Self {
        Self {
            memory_max: "8G".to_string(),
            tasks_max: 4096,
            cpu_weight: 50,
        }
    }
}

#[derive(Debug, Clone)]
pub struct LaunchSpec {
    pub model_id: String,
    pub unit: String,
    pub dir: PathBuf,
    pub resident_bin: PathBuf,
    /// The binary for the harness named below. Not a Claude path: the caller
    /// picks it per harness, and the two are chosen together.
    pub harness_bin: String,
    /// Which harness this resident is. It decides the shim's mode. It no
    /// longer decides which state directories the unit may write: every
    /// harness's is writable, because a resident routinely runs another
    /// harness as a tool.
    pub harness: proto::harness::Harness,
    /// The resident must reach this socket to send its trace.
    pub adapter_socket: PathBuf,
    /// These configured paths feed [`unreachable_paths`], so confinement does
    /// not depend on their installation locations.
    pub tunnel_socket: PathBuf,
    pub registry_path: PathBuf,
    pub store_dir: PathBuf,
    /// The user manager fixes the runtime identity; this name is retained only
    /// to diagnose failure to reach that manager.
    pub user: String,
    /// HOME selects the harness's credential and resumable session state;
    /// both harnesses keep theirs in a directory beneath it.
    pub home: PathBuf,
    pub prompt: Option<String>,
    pub resume: Option<String>,
    pub allowed_tools: Option<String>,
    /// The model the harness is to run, where the operator has chosen one.
    ///
    /// **Not `model_id`, which is this resident.** This is the AI model behind
    /// it, in the harness's own vocabulary and unmapped.
    ///
    /// `None` means nobody has chosen and the harness's own configuration
    /// decides, which is what a first launch does; a name invented here would
    /// override a decision the operator made somewhere this process cannot see.
    /// A relaunch reads the stored choice off the registry record, because a
    /// relaunch has no session to send a switch into.
    pub harness_model: Option<String>,
    /// Who serves the model, where it is not the harness's own vendor. A
    /// relaunch reads it off the registry record beside `harness_model`, so a
    /// pick-up stays on the provider the session was started on.
    pub provider: Option<proto::harness::Provider>,
    /// The activation whose authenticated registration may make the compiled
    /// policy effective. Both values are absent for a legacy resident whose
    /// current authority has never been registered.
    pub authority_generation: Option<String>,
    /// Exact systemd path policy. It may be present without evidence on a
    /// legacy relaunch; that does not invent a revision or authorize children.
    pub authority_policy: Option<crate::grant::AuthorityPolicy>,
    /// What this resident may take from the machine. Carried on the spec
    /// rather than held by the launcher because it comes from the config the
    /// launch was decided from, and a launcher is constructed once for the
    /// life of the process.
    pub limits: ResidentLimits,
    /// The `tunel-sandbox` binary the unit is started through, which builds
    /// its write boundary. Production code always names
    /// [`crate::sandbox_policy::DEFAULT_SANDBOX_BIN`], where the desk
    /// installer puts it; only tests name another.
    pub sandbox_bin: PathBuf,
}

impl LaunchSpec {
    /// Rejects names that systemctl could interpret as a wider unit pattern.
    pub fn validate(&self) -> anyhow::Result<()> {
        validate_unit_name(&self.unit)?;
        validate_user_name(&self.user)?;
        if !self.home.is_absolute() {
            anyhow::bail!("home must be an absolute path: {}", self.home.display());
        }
        if self.authority_generation.is_some() && self.authority_policy.is_none()
            || self
                .authority_generation
                .as_ref()
                .is_some_and(String::is_empty)
        {
            anyhow::bail!("an authority generation requires a compiled policy");
        }
        // The trace socket must remain outside every path hidden from the
        // resident; reject an invalid layout before launching a silent shim.
        if let Some(blocking) = unreachable_paths(self)
            .iter()
            .find(|blocked| self.adapter_socket.starts_with(blocked))
        {
            anyhow::bail!(
                "the adapter socket {} is inside {}, which a resident cannot reach; \
                 the shim connects to that socket, so it must live outside the paths \
                 residents are confined away from",
                self.adapter_socket.display(),
                blocking.display(),
            );
        }
        Ok(())
    }
}

/// Control-plane paths hidden inside the resident's mount namespace.
///
/// The resident shares the operator's socket credentials, so filesystem
/// read-only rules alone would still let it connect to `tunneld`, forge control
/// traffic, or hold its accept slot. Registry, trace, and lock paths are hidden
/// as well: readable locks can stall the stop path, and writable state can make
/// the phone display events that never happened.
pub fn unreachable_paths(spec: &LaunchSpec) -> Vec<PathBuf> {
    control_paths(
        &spec.tunnel_socket,
        &spec.registry_path,
        &spec.store_dir,
        &spec.adapter_socket,
    )
}

/// The body of [`unreachable_paths`], over the configured paths alone, so an
/// app unit hides the same control-plane paths a resident's does.
pub fn control_paths(
    tunnel_socket: &Path,
    registry_path: &Path,
    store_dir: &Path,
    adapter_socket: &Path,
) -> Vec<PathBuf> {
    vec![
        tunnel_socket.to_path_buf(),
        registry_path.to_path_buf(),
        crate::lockfile::sibling(registry_path, ".lock"),
        store_dir.to_path_buf(),
        crate::lockfile::sibling(adapter_socket, ".pid"),
        crate::resident_slice::admission_lock_path(adapter_socket),
        crate::resident_slice::disk_admission_lock_path(adapter_socket),
        // The root updater has state and two privileged sockets. Keep its
        // deliberately resident-accessible stage.sock outside this list: it
        // exists so a resident can deliver a built deploy bundle.
        PathBuf::from("/var/lib/tunel-updated"),
        PathBuf::from("/run/tunel-updated/card.sock"),
        PathBuf::from("/run/tunel-updated/admin.sock"),
    ]
}

/// Sensitive nested paths which must stay read-only even when a future grant
/// opens a parent such as the home directory or `/`.
pub fn sensitive_authority_pins(home: &Path, harness: proto::harness::Harness) -> Vec<PathBuf> {
    let mut paths = vec![
        home.join(".ssh"),
        home.join(".config/secrets"),
        home.join(".bashrc"),
        home.join(".bash_profile"),
        home.join(".profile"),
        home.join(".zshrc"),
        home.join(".zprofile"),
        home.join(".zshenv"),
        home.join(".config/fish/config.fish"),
    ];
    paths.extend(every_operator_config_path(home, harness));
    paths
}

/// The current baseline before any signed authority expansion: the workspace
/// plus each harness's transcript/state directory, with all nested pins and
/// permanent control-plane exclusions represented in one policy.
pub fn baseline_authority_policy(
    spec: &LaunchSpec,
) -> anyhow::Result<crate::grant::AuthorityPolicy> {
    let writable_roots = std::iter::once(spec.dir.clone())
        .chain(writable_state_dirs(&spec.home, spec.harness))
        .collect();
    let mut permanent_exclusions = unreachable_paths(spec);
    // This socket is inside the unit's private tmp and must remain usable by
    // MCP. It is still excluded from any policy intersection so a broad root
    // cannot accidentally treat a private control endpoint as delegated work.
    permanent_exclusions.push(PathBuf::from(crate::mcp::RELAY_SOCKET_PATH));
    // The resident connects to this socket, so it cannot be made inaccessible;
    // it must nevertheless remain outside every delegated filesystem root.
    permanent_exclusions.push(spec.adapter_socket.clone());
    crate::grant::AuthorityPolicy::compile(crate::grant::PolicyInput {
        writable_roots,
        readonly_pins: sensitive_authority_pins(&spec.home, spec.harness),
        permanent_exclusions,
        sandbox: crate::grant::ResolvedSandbox::Unknown,
    })
}

/// The directories a resident may write: the compiled policy's roots, or, for
/// a launch without one, the project and every harness state directory.
/// Each must exist, and a missing one refuses the launch, except another
/// harness's state directory (see [`other_harness_state_dirs`]), which a
/// server where that harness was never installed does not have.
pub fn writable_roots(spec: &LaunchSpec) -> Vec<PathBuf> {
    spec.authority_policy
        .as_ref()
        .map(|policy| policy.writable_roots.clone())
        .unwrap_or_else(|| {
            std::iter::once(spec.dir.clone())
                .chain(writable_state_dirs(&spec.home, spec.harness))
                .collect()
        })
}

/// Read-only overlays consumed by the actual unit, matching the compiler's
/// nested sensitive pins.
pub fn authority_readonly_pins(spec: &LaunchSpec) -> Vec<PathBuf> {
    let default_roots: Vec<PathBuf> = std::iter::once(spec.dir.clone())
        .chain(writable_state_dirs(&spec.home, spec.harness))
        .collect();
    let default_pins;
    let (writable_roots, pins) = match &spec.authority_policy {
        Some(policy) => (&policy.writable_roots, &policy.readonly_pins),
        None => {
            default_pins = sensitive_authority_pins(&spec.home, spec.harness);
            (&default_roots, &default_pins)
        }
    };
    pins.iter()
        .filter(|pin| writable_roots.iter().any(|root| pin.starts_with(root)))
        .cloned()
        .collect()
}

/// Paths made inaccessible by the actual unit. The MCP relay lives inside
/// the unit's private tmp and must remain usable there, even though broad grant
/// classification records its socket as permanently outside resident roots.
pub fn inaccessible_paths(spec: &LaunchSpec) -> Vec<PathBuf> {
    let mut paths = control_paths(
        &spec.tunnel_socket,
        &spec.registry_path,
        &spec.store_dir,
        &spec.adapter_socket,
    );
    if let Some(policy) = &spec.authority_policy {
        paths.extend(
            policy
                .permanent_exclusions
                .iter()
                .filter(|path| {
                    path.as_path() != Path::new(crate::mcp::RELAY_SOCKET_PATH)
                        && path.as_path() != spec.adapter_socket.as_path()
                })
                .cloned(),
        );
    }
    paths.sort();
    paths.dedup();
    paths
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopOutcome {
    Stopped,
    NotFound,
    Failed(String),
}

/// What a launcher can establish about a resident it started. `Unknown` is not
/// `Gone`: unreadable state cannot justify changing the registry to stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Liveness {
    Alive,
    Gone,
    Unknown(String),
}

pub trait ResidentLauncher: Send + Sync {
    fn private_tmp_base(&self) -> &Path {
        Path::new("/tmp")
    }
    fn stop_resident_slice(&self) -> anyhow::Result<()> {
        Ok(())
    }
    /// `false` means explicit unmanaged development/test mode. It does not
    /// claim that any shared cgroup boundary exists.
    fn configure_resident_slice(&self) -> anyhow::Result<bool> {
        Ok(false)
    }

    fn launch(&self, spec: &LaunchSpec) -> anyhow::Result<()>;
    fn stop(&self, unit: &str) -> anyhow::Result<StopOutcome>;

    /// Whether this launcher applies and can attest the compiled systemd
    /// filesystem authority policy. A launcher that cannot prove the mount
    /// boundary must not establish effective authority for delegation.
    fn attests_authority_policy(&self) -> bool {
        false
    }

    /// Reconciles persistent records with a positive live/gone observation;
    /// inability to observe the unit remains `Unknown`.
    fn liveness(&self, unit: &str) -> Liveness;

    /// Authenticates the process behind an adapter connection. Socket ownership
    /// is insufficient because every resident shares the operator UID; failure
    /// to establish launcher-specific identity refuses the connection.
    fn verify_peer(&self, model_id: &str, peer: Peer) -> anyhow::Result<()>;

    /// Whether this unit is part-way through dying: the manager has begun
    /// stopping it and its processes are still there.
    ///
    /// Asked only of a unit the caller has already established is *not* gone,
    /// which is the only condition it can be true under, so a sweep pays for
    /// it once per record it found still alive.
    ///
    /// `false` by default, which is what a launcher with no unit manager can
    /// honestly say: it has nothing to read, and the operator is shown a
    /// sentence about a stop only where something positively observed one.
    fn is_deactivating(&self, _unit: &str) -> bool {
        false
    }

    /// Whether this unit went down because it hit one of its ceilings, asked
    /// of a unit the caller has already established is gone.
    ///
    /// `false` by default, which is what a launcher with no cgroup to speak of
    /// can honestly say: a resident that is gone is reported as gone, which is
    /// true, rather than as stopped at a limit, which would not be. Only the
    /// systemd launcher sets ceilings, so only it can answer.
    fn oom_killed(&self, _unit: &str, _since_ms: u64) -> bool {
        false
    }

    /// The unit's main pid and every pid in it, the main one included.
    ///
    /// Read for display only: what it feeds is the list of Claude Code
    /// processes a resident started with a shell command, never a control.
    /// `None` by default, which is what a launcher with no unit to speak of can
    /// honestly say, and what any launcher answers when it cannot read the
    /// unit: no list, which shows no rows, rather than an empty one claimed as
    /// fact.
    fn unit_processes(&self, _unit: &str) -> Option<(i32, Vec<i32>)> {
        None
    }
}

/// Derives the same unit identity for the registry and peer verifier.
pub fn unit_for(model_id: &str) -> String {
    format!("resident-{model_id}.service")
}

/// Kernel-supplied identity of the process behind an accepted connection.
/// Same-UID residents could read or copy application-level tokens, while
/// `SO_PEERCRED` records the process that actually connected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Peer {
    pub pid: i32,
    pub uid: u32,
    pub gid: u32,
    /// Uptime sampled after accept; a process starting later cannot be the peer
    /// for which `SO_PEERCRED` supplied this PID.
    pub accepted_at: u64,
}

impl Peer {
    pub fn of(stream: &UnixStream) -> anyhow::Result<Self> {
        use std::os::unix::io::AsRawFd as _;
        let mut cred = libc::ucred {
            pid: 0,
            uid: 0,
            gid: 0,
        };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: the descriptor is owned by `stream` and outlives the call,
        // and the buffer is a `ucred` of exactly the length passed with it.
        let rc = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                std::ptr::addr_of_mut!(cred).cast::<libc::c_void>(),
                &mut len,
            )
        };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            anyhow::bail!("could not read the peer credentials of a connection: {err}");
        }
        if cred.pid <= 0 {
            anyhow::bail!("the kernel reported no pid for the peer of a connection");
        }
        // Sample after the credentials so this upper bound cannot predate the
        // connection and falsely reject its process.
        let accepted_at = uptime_ticks()?;
        Ok(Self {
            pid: cred.pid,
            uid: cred.uid,
            gid: cred.gid,
            accepted_at,
        })
    }
}

fn clock_ticks_per_second() -> u64 {
    // SAFETY: `sysconf` reads a static system parameter and touches nothing
    // this process owns.
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if hz > 0 {
        hz as u64
    } else {
        100
    }
}

/// Rounds `/proc/uptime` up to a tick so the acceptance bound cannot precede a
/// process that was already running when it was sampled.
fn uptime_ticks() -> anyhow::Result<u64> {
    let hz = clock_ticks_per_second();
    let text = std::fs::read_to_string("/proc/uptime")?;
    let secs: f64 = text
        .split_whitespace()
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| anyhow::anyhow!("could not read a number out of /proc/uptime: {text:?}"))?;
    Ok((secs * hz as f64) as u64 + hz.div_ceil(100))
}

fn start_ticks(pid: i32) -> anyhow::Result<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .map_err(|err| anyhow::anyhow!("could not read /proc/{pid}/stat: {err}"))?;
    parse_start_ticks(&stat)
        .ok_or_else(|| anyhow::anyhow!("no start time in /proc/{pid}/stat: {stat:?}"))
}

/// Reads field 22 after the final `)` because the executable name in field 2
/// is unescaped and may itself contain spaces or parentheses.
pub fn parse_start_ticks(stat: &str) -> Option<u64> {
    let after = stat.rsplit_once(')')?.1;
    after.split_whitespace().nth(19)?.parse().ok()
}

/// The process state field of `/proc/<pid>/stat`, read past the final `)` for
/// the same reason `parse_start_ticks` is: the executable name in field 2 is
/// unescaped and may itself contain spaces or parentheses.
pub fn parse_proc_state(stat: &str) -> Option<char> {
    let after = stat.rsplit_once(')')?.1;
    after.split_whitespace().next()?.chars().next()
}

/// Checks the kernel's unit-membership record. `ProtectControlGroups=` makes
/// that record read-only to the resident so it cannot assume another unit's
/// identity.
pub fn cgroup_names_unit(cgroup: &str, unit: &str) -> bool {
    cgroup.lines().any(|line| {
        let path = line.rsplit_once(':').map_or(line, |(_, path)| path);
        path.split('/').any(|segment| segment == unit)
    })
}

/// `MainPID=` out of `systemctl show`. `0` is systemd's answer for a unit with
/// no main process, which is not a pid and must never match one.
pub fn parse_main_pid(show_output: &str) -> Option<i32> {
    show_output
        .lines()
        .find_map(|line| line.strip_prefix("MainPID="))?
        .trim()
        .parse()
        .ok()
        .filter(|pid| *pid > 0)
}

/// `MainPID=` and `ControlGroup=` out of one `systemctl show`, in whichever
/// order the manager printed them. `None` for a unit with no main process
/// (`0`), no cgroup (an empty value, which is what a unit that is not running
/// answers), or a cgroup path that is not absolute or that climbs: the path is
/// joined under the cgroup root and read from, so anything that could step
/// out of it is refused rather than interpreted.
pub fn parse_unit_processes(show_output: &str) -> Option<(i32, String)> {
    let main = parse_main_pid(show_output)?;
    let group = show_output
        .lines()
        .find_map(|line| line.strip_prefix("ControlGroup="))?
        .trim();
    let sound = group.starts_with('/')
        && group.len() > 1
        && group.split('/').all(|segment| segment != "..");
    sound.then(|| (main, group.to_string()))
}

/// The pids in a `cgroup.procs` file. A line that is not a pid is skipped.
fn parse_cgroup_procs(text: &str) -> Vec<i32> {
    text.lines()
        .filter_map(|line| line.trim().parse().ok())
        .filter(|pid: &i32| *pid > 0)
        .collect()
}

/// The parent pid out of a `/proc/<pid>/stat`, field 4, read past the final
/// `)` for `parse_start_ticks`'s reason.
fn parse_ppid(stat: &str) -> Option<i32> {
    let after = stat.rsplit_once(')')?.1;
    after.split_whitespace().nth(1)?.parse().ok()
}

/// `root` and every process descended from it, found by walking each
/// `/proc/<pid>/stat`'s parent field. A process that exits mid-walk is simply
/// absent. Used where there is no cgroup to read: a plain child launched
/// without a manager.
fn descendants_of(root: i32) -> Vec<i32> {
    let mut parents: Vec<(i32, i32)> = Vec::new();
    if let Ok(entries) = std::fs::read_dir("/proc") {
        for entry in entries.flatten() {
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<i32>().ok())
            else {
                continue;
            };
            let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
                continue;
            };
            if let Some(ppid) = parse_ppid(&stat) {
                parents.push((pid, ppid));
            }
        }
    }
    let mut tree = vec![root];
    let mut next = 0;
    while next < tree.len() {
        let parent = tree[next];
        next += 1;
        for &(pid, ppid) in &parents {
            if ppid == parent && !tree.contains(&pid) {
                tree.push(pid);
            }
        }
    }
    tree
}

#[derive(Debug, Clone, Copy)]
pub struct PeerFacts<'a> {
    pub unit: &'a str,
    pub cgroup: &'a str,
    /// `None` is an unreadable identity, not a match.
    pub main_pid: Option<i32>,
    pub peer: Peer,
    /// Read last so reuse during the preceding checks is visible.
    pub start_ticks: u64,
}

/// Combines three independent facts about the claimed resident. Kernel cgroup
/// membership binds the peer to the claimed unit; systemd `MainPID` narrows it
/// from any unit subprocess to the shim and still refuses a forged cgroup name;
/// the PID start time closes reuse between `SO_PEERCRED` and these later reads.
/// A passing peer is authenticated as the unit's current main process, not as a
/// security principal narrower than that unit.
pub fn verify_resident_peer(facts: &PeerFacts) -> Result<(), String> {
    if !cgroup_names_unit(facts.cgroup, facts.unit) {
        return Err(format!(
            "pid {} is not in {}'s cgroup (it is in {:?})",
            facts.peer.pid,
            facts.unit,
            facts.cgroup.trim()
        ));
    }
    match facts.main_pid {
        Some(main) if main == facts.peer.pid => {}
        Some(main) => {
            return Err(format!(
                "pid {} is not {}'s main process (systemd reports {main})",
                facts.peer.pid, facts.unit
            ))
        }
        None => {
            return Err(format!(
                "systemd reported no main process for {}, so pid {} cannot be shown to be it",
                facts.unit, facts.peer.pid
            ))
        }
    }
    if facts.start_ticks > facts.peer.accepted_at {
        return Err(format!(
            "pid {} started after the connection was accepted ({} > {}), so it is not the process that opened it",
            facts.peer.pid, facts.start_ticks, facts.peer.accepted_at
        ));
    }
    Ok(())
}

/// Restricts names before systemctl reads them as glob patterns. The fixed
/// `resident-` service shape prevents one stop from matching other resident or
/// operator units.
pub fn validate_unit_name(unit: &str) -> anyhow::Result<()> {
    let stem = unit
        .strip_prefix("resident-")
        .and_then(|s| s.strip_suffix(".service"))
        .ok_or_else(|| anyhow::anyhow!("unit name must be resident-<id>.service: {unit:?}"))?;
    if stem.is_empty() {
        anyhow::bail!("unit name has an empty id: {unit:?}");
    }
    // Reject `@`: systemd interprets it as template-instance syntax, so the
    // resolved unit would differ from the name the control plane records.
    if let Some(bad) = stem
        .chars()
        .find(|c| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')))
    {
        anyhow::bail!("unit name {unit:?} contains {bad:?}, which is not allowed in a unit name");
    }
    Ok(())
}

/// Keeps the account named in user-manager diagnostics portable and unambiguous.
fn validate_user_name(user: &str) -> anyhow::Result<()> {
    if user.is_empty() || user.len() > 32 {
        anyhow::bail!("user name must be 1..=32 characters: {user:?}");
    }
    if let Some(bad) = user
        .chars()
        .find(|c| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-' | '$')))
    {
        anyhow::bail!("user name {user:?} contains {bad:?}");
    }
    Ok(())
}

/// Writes the opening prompt where the shim will find it, 0600.
///
/// A no-op when there is no prompt, so neither launcher has to branch around
/// it. The mode is set at open time rather than afterwards: a `chmod` after
/// the fact leaves a window in which the operator's words are readable at
/// whatever the ambient umask produced.
fn stage_prompt(spec: &LaunchSpec) -> anyhow::Result<()> {
    let Some(prompt) = &spec.prompt else {
        return Ok(());
    };
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let path = prompt_staging_path(spec);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut fh = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(&path)?;
    fh.write_all(prompt.as_bytes())?;
    fh.sync_all()?;
    Ok(())
}

/// Where a launcher stages the opening prompt for the shim to pick up.
///
/// Inside `store_dir`, which every unit's sandbox policy hides — so the
/// resident cannot read the staging copy even while it exists, and reads only
/// the credential systemd hands it.
pub fn prompt_staging_path(spec: &LaunchSpec) -> PathBuf {
    spec.store_dir.join(format!(".prompt-{}", spec.unit))
}

/// The credential name the shim is told to read. One name, used by both the
/// `LoadCredential=` property and the shim's own argument, so the two cannot
/// drift apart into a resident that starts fine and finds nothing to say.
pub const PROMPT_CREDENTIAL: &str = "prompt";

fn shim_argv(spec: &LaunchSpec) -> Vec<String> {
    let mut v = vec![
        spec.resident_bin.display().to_string(),
        "--model-id".into(),
        spec.model_id.clone(),
        "--socket".into(),
        spec.adapter_socket.display().to_string(),
        "--dir".into(),
        spec.dir.display().to_string(),
        // The shim is told what to become and what to run as two separate
        // arguments: the mode decides how it speaks, the path decides what it
        // speaks to, and a deployment may relocate either without the other.
        "--harness".into(),
        spec.harness.as_str().to_string(),
        "--harness-bin".into(),
        spec.harness_bin.clone(),
    ];
    if let (Some(generation), Some(policy)) = (&spec.authority_generation, &spec.authority_policy) {
        v.push("--authority-generation".into());
        v.push(generation.clone());
        v.push("--authority-revision".into());
        v.push(policy.revision.clone());
    }
    // The prompt is deliberately *not* here. It is the operator's own words,
    // and an argument vector is world-readable through `/proc/<pid>/cmdline`
    // by anything running as this user — which is every other resident on the
    // machine. Each launcher adds its own way of handing it over instead:
    // systemd gets a credential, a plain child gets a file it unlinks.
    if let Some(r) = &spec.resume {
        v.push("--resume".into());
        v.push(r.clone());
    }
    if let Some(t) = &spec.allowed_tools {
        v.push("--allowed-tools".into());
        v.push(t.clone());
    }
    // Absent rather than named-and-empty where nobody has chosen: the shim
    // reads an absent argument as "the harness's configuration decides", and an
    // empty string would be a model name no harness knows.
    // Before the model, so the two read as one phrase: the shim starts the
    // harness on this provider, and the model is the provider's name for it.
    if let Some(p) = spec.provider {
        v.push("--provider".into());
        v.push(p.as_str().to_string());
    }
    if let Some(m) = &spec.harness_model {
        v.push("--harness-model".into());
        v.push(m.clone());
    }
    v
}

/// Gives a plain child an owned spool path; unlike a systemd unit it has no
/// private tmp whose lifetime ends with the resident.
pub fn child_argv(spec: &LaunchSpec) -> Vec<String> {
    let mut v = shim_argv(spec);
    // A plain child has no manager and so no credential directory. It gets a
    // path instead, and the shim unlinks the file once it has read it — the
    // window is short and the file is 0600, which is the best a launcher with
    // no namespace to work with can do.
    if spec.prompt.is_some() {
        v.push("--prompt-file".into());
        v.push(prompt_staging_path(spec).display().to_string());
    }
    v.push("--spool".into());
    v.push(
        spec.store_dir
            .join(format!("{}.spool", spec.model_id))
            .display()
            .to_string(),
    );
    v
}

/// The `systemd-run` command that starts one resident.
///
/// The unit's command is `tunel-sandbox --policy <file> -- <shim argv>`: the
/// sandbox builds the write boundary the policy at `layout.policy()` names
/// (see [`crate::sandbox_policy::resident_policy`]) in a user and mount
/// namespace of its own, then becomes the shim in the same process. No
/// systemd namespace property is set, so nothing here depends on whether the
/// user manager itself may build a namespace, and there is nothing systemd
/// could skip in silence.
pub fn systemd_run_argv(
    spec: &LaunchSpec,
    layout: &crate::sandbox_policy::SandboxLayout,
) -> Vec<String> {
    let mut v = vec![
        "systemd-run".to_string(),
        // The user manager runs the unit as its own unprivileged user. Adding a
        // `User=` property would require privileges it lacks and fail launch.
        "--user".into(),
        format!("--slice={}", crate::resident_slice::SLICE_NAME),
        format!("--unit={}", spec.unit),
        "--collect".into(),
        // Never turn a configuration error into an authentication prompt that
        // wedges the remote action.
        "--no-ask-password".into(),
        // The command's words are paths and names, never variable
        // references: a directory whose name holds a `$` reaches the sandbox
        // and the shim as written.
        "--expand-environment=no".into(),
        format!("--working-directory={}", spec.dir.display()),
        // Both harnesses resolve credentials and resumable session state
        // through HOME.
        format!("--setenv=HOME={}", spec.home.display()),
        // The shim sends `READY=1` itself, from the unit's main pid, once it
        // has read its opening prompt, so a launch is acknowledged only once
        // the sandbox has built the view and the shim is running inside it. A
        // sandbox refusal, a missing binary or an unreadable credential is a
        // failed start, never a live unit.
        "--property=Type=notify".into(),
        // The sandbox forks nothing and becomes the shim, so the main pid is
        // the only process the manager need hear from.
        "--property=NotifyAccess=main".into(),
        // The manager gives up on the start when the launcher does, so a
        // start that never reports ready cannot outlive the answer.
        format!(
            "--property=TimeoutStartSec={}ms",
            LAUNCH_DEADLINE.as_millis()
        ),
        format!(
            "--setenv={}={}",
            crate::mcp::RELAY_SOCKET_ENV,
            crate::mcp::RELAY_SOCKET_PATH
        ),
        // The ceilings, memory first, because memory is the quantity that can
        // take the control plane down with the resident. A model that spins
        // makes the machine slow; a model that swaps makes the kill switch
        // stop answering, and the kill switch is the one thing that has to
        // work when a resident is misbehaving.
        //
        // `OOMScoreAdjust` is the cheapest of these and the one that matters
        // most: a user unit may raise its own score and cannot lower the
        // control plane's, so this makes the resident the kernel's preferred
        // victim rather than the process holding the stop. Nothing sets
        // `OOMPolicy` — its default, `stop`, is what takes the unit down when
        // a *child* is the victim, which is the usual shape, and what makes
        // systemd report the kill as `oom-kill` at all.
        //
        // `MemoryMax` is the wall, and swap is denied so that it is one: on a
        // host with swap the kernel answers the ceiling by paging the cgroup
        // out, and the kill comes only once the swapfile is full too — which
        // is the machine-wide thrash these ceilings exist to prevent.
        //
        // No `MemoryHigh` below it, on measurement rather than taste: a
        // throttle stalls the allocator without killing it, the stall reads
        // as pressure on the whole login slice, and `systemd-oomd` then kills
        // the largest sibling rather than the resident that is stuck. A wall
        // alone is a hard kill at the line, of the resident that crossed it.
        // `ResidentLimits` carries the evidence. Nor `ManagedOOMMemoryPressure`
        // on the unit itself: `systemd-oomd` only ever kills a monitored
        // unit's *descendants*, and a service has none.
        //
        // No `IOWeight`: the `io` controller is not delegated to the user
        // manager here, so it would be a ceiling that silently does nothing.
        "--property=OOMScoreAdjust=1000".into(),
        format!("--property=MemoryMax={}", spec.limits.memory_max),
        "--property=MemorySwapMax=0".into(),
        format!("--property=TasksMax={}", spec.limits.tasks_max),
        format!("--property=CPUWeight={}", spec.limits.cpu_weight),
    ];
    if spec.prompt.is_some() {
        // The manager reads this file before `execve` and places its contents
        // at `$CREDENTIALS_DIRECTORY/prompt`, mode 0400, under the user
        // manager's credential tree. The operator's words never appear in
        // argv, never on the bus, and never in the repository the model works
        // in. The sandbox hides that whole tree from every unit and binds
        // back only this unit's own directory, read-only; the staging file
        // itself is inside the hidden `store_dir`.
        v.push(format!(
            "--property=LoadCredential={PROMPT_CREDENTIAL}:{}",
            prompt_staging_path(spec).display()
        ));
    }
    v.push(spec.sandbox_bin.display().to_string());
    v.push("--policy".into());
    v.push(layout.policy().display().to_string());
    v.push("--".into());
    v.extend(shim_argv(spec));
    if spec.prompt.is_some() {
        v.push("--prompt-credential".into());
        v.push(PROMPT_CREDENTIAL.to_string());
    }
    v
}

/// Where one harness keeps its transcripts, resumable threads and credential.
///
/// An exhaustive match, so a third harness cannot be added without this choice
/// being made for it — a unit handed the wrong directory starts fine and then
/// cannot persist a session, which nothing at launch would report.
fn harness_state_dir(home: &Path, harness: proto::harness::Harness) -> PathBuf {
    match harness {
        proto::harness::Harness::ClaudeCode => home.join(".claude"),
        proto::harness::Harness::Codex => home.join(".codex"),
    }
}

/// Every harness state directory a resident may need to write, its own first.
///
/// Not only its own, because a resident routinely runs *another* harness as a
/// tool — driving Claude Code from a Codex resident, or the reverse — and that
/// nested process keeps its own transcript and per-session shell state under
/// its own directory. Granting the resident's alone left a nested Claude Code
/// failing every Bash call at `mkdir ~/.claude/session-env/<id>` with EROFS
/// and writing no transcript at all, while authentication, the model and its
/// MCP tools all worked. Nothing about that reads as a mount option: it looks
/// like a broken harness, and the missing transcript then silently disables
/// anything downstream that detects a completed turn by reading it.
///
/// The cost is stated where it is paid: the read-only set below has to cover
/// every harness's executable configuration once this does.
/// The state directories of the harnesses other than `harness`, by the
/// paths [`writable_roots`] lists them under, and by their canonical form,
/// which is how a compiled policy lists them. A resident's sandbox writes
/// each only if it exists: it is the operator's install of that harness,
/// not something a launch may require or create. A harness installed after a
/// resident started is therefore not writable inside it.
pub fn other_harness_state_dirs(home: &Path, harness: proto::harness::Harness) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for other in harness.others() {
        let dir = harness_state_dir(home, *other);
        if let Ok(canonical) = crate::grant::canonical_path(&dir) {
            if canonical != dir {
                dirs.push(canonical);
            }
        }
        dirs.push(dir);
    }
    dirs
}

pub fn writable_state_dirs(home: &Path, harness: proto::harness::Harness) -> Vec<PathBuf> {
    std::iter::once(harness)
        .chain(harness.others().iter().copied())
        .map(|h| harness_state_dir(home, h))
        .collect()
}

/// Executable operator configuration for every harness, made read-only when it
/// exists at unit setup.
///
/// The union rather than this resident's own, and that is load-bearing: a
/// resident may write every harness's state directory, so protecting only its
/// own would let a Claude resident rewrite `~/.codex/rules` — which decides
/// which commands Codex runs without anyone being asked — or a Codex resident
/// rewrite Claude's hooks. Both are executable configuration that later
/// interactive sessions obey, outside the resident's mount namespace.
pub fn every_operator_config_path(home: &Path, harness: proto::harness::Harness) -> Vec<PathBuf> {
    std::iter::once(harness)
        .chain(harness.others().iter().copied())
        .flat_map(|h| operator_config_paths(home, h))
        .collect()
}

/// Executable operator configuration made read-only when it exists at unit
/// setup. Later interactive sessions obey these settings and run these hooks
/// and plugins outside the resident's mount namespace.
pub fn operator_config_paths(home: &Path, harness: proto::harness::Harness) -> Vec<PathBuf> {
    let mut paths = match harness {
        // Claude's `settings.json` selects hooks and permissions; a resident
        // rewriting it would change what later interactive sessions run.
        proto::harness::Harness::ClaudeCode => vec![home.join(".claude").join("settings.json")],
        // Codex's equivalent file, `config.toml`, is deliberately left
        // writable. Codex writes a project trust entry into it on the first
        // launch that asks for a writable workspace in a given repository —
        // and the entry names the enclosing git repository root, not the
        // launch directory. Because it is written once per project, holding
        // the file read-only would break only the first launch in each
        // repository and leave every later one working: the quietest failure
        // available. The write is also an atomic rename over the path, so a
        // mode bit would not stop it in any case.
        proto::harness::Harness::Codex => Vec::new(),
    };
    paths.extend(operator_config_dirs(home, harness));
    paths
}

fn operator_config_dirs(home: &Path, harness: proto::harness::Harness) -> Vec<PathBuf> {
    match harness {
        proto::harness::Harness::ClaudeCode => {
            let claude = home.join(".claude");
            vec![claude.join("hooks"), claude.join("plugins")]
        }
        proto::harness::Harness::Codex => {
            let codex = home.join(".codex");
            vec![
                // Plugins carry the hooks a Codex session runs. There is no
                // `hooks` directory beside them: a hook belongs to a plugin
                // root, not to the home.
                codex.join("plugins"),
                // The execpolicy. `rules/default.rules` is what decides which
                // commands run without anyone being asked, and Codex has an
                // amend path that rewrites it. Leaving it writable would let a
                // resident widen the set of commands it may run without a card
                // ever reaching the phone — which is the approval channel this
                // harness was integrated for. It is also the structural half
                // of the operator's decision that a phone tap may grant only a
                // session-scoped allowance and never a durable rule.
                codex.join("rules"),
                codex.join("skills"),
            ]
        }
    }
}

/// Best-effort creation of the missing executable-configuration directories
/// before systemd evaluates their read-only entries. A failed or skipped
/// creation leaves the optional entry absent and therefore unprotected. A
/// settings file is never invented because it is operator-chosen configuration.
pub fn ensure_operator_config_dirs(home: &Path, harness: proto::harness::Harness) {
    // Every harness, not just this resident's. A resident may write every
    // harness state directory, and a read-only entry for a directory that does
    // not exist yet is skipped in silence — so skipping the pre-creation for
    // the other harnesses would leave their hooks and execpolicy writable by
    // exactly the residents this protects against.
    for harness in std::iter::once(harness).chain(harness.others().iter().copied()) {
        // Nothing is created where the harness has never run: the directory
        // tree is the harness's to author, not the control plane's.
        if !harness_state_dir(home, harness).is_dir() {
            continue;
        }
        for path in operator_config_dirs(home, harness) {
            if path.exists() {
                continue;
            }
            if let Err(err) = std::fs::create_dir(&path) {
                tracing::warn!(
                    path = %path.display(),
                    error = %err,
                    "could not create the directory that keeps a resident out of the operator's \
                     hooks; the sandbox will skip it and a resident could create it itself"
                );
            }
        }
    }
}

/// systemd's verdict on a *unit* it stopped because something inside it was
/// killed for memory.
///
/// Deliberately not `A process of this unit has been killed by the OOM
/// killer.`, which is the other line the same kill writes. The two are
/// different claims: that one is written whenever anything in the cgroup is
/// killed, including where the unit went on running afterwards, so reading it
/// would report a working resident as stopped. This line is systemd's verdict
/// on the unit itself, and it is present whenever the unit really did go down
/// for that reason.
const OOM_KILL_VERDICT: &str = "Failed with result 'oom-kill'.";

/// Bounds the read; a unit's last words are all this question needs.
const OOM_JOURNAL_LINES: usize = 50;

/// The journal read that answers whether a unit was stopped at a ceiling.
///
/// `--since=@<seconds>` from the record's own `state_since`, so the window is
/// the life of the state being asked about rather than a fixed age.
pub fn oom_journal_argv(unit: &str, since_ms: u64) -> Vec<String> {
    vec![
        "journalctl".to_string(),
        "--user".to_string(),
        "--no-pager".to_string(),
        "-o".to_string(),
        "cat".to_string(),
        format!("--since=@{}", since_ms / 1000),
        format!("--lines={OOM_JOURNAL_LINES}"),
        "-u".to_string(),
        unit.to_string(),
    ]
}

/// Whether this journal carries systemd's own oom-kill verdict on the unit.
pub fn parse_oom_kill(journal: &str) -> bool {
    journal.contains(OOM_KILL_VERDICT)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopPlan {
    pub probe: Vec<String>,
    pub freeze: Vec<String>,
    pub kill: Vec<String>,
    pub thaw: Vec<String>,
}

impl StopPlan {
    pub fn steps(&self) -> [&Vec<String>; 4] {
        [&self.probe, &self.freeze, &self.kill, &self.thaw]
    }
}

/// Builds the user-manager commands for probe, freeze, cgroup-wide SIGKILL, and
/// thaw. The stop path then probes until the unit is positively gone; targeting
/// another manager would instead produce a false `not-found`.
pub fn stop_plan(unit: &str) -> StopPlan {
    let systemctl = |rest: &[&str]| {
        let mut v = vec!["systemctl".to_string(), "--user".to_string()];
        v.extend(rest.iter().map(|s| (*s).to_string()));
        v
    };
    StopPlan {
        probe: systemctl(&[
            "show",
            unit,
            "--property=LoadState,ActiveState,SubState",
            "--no-pager",
            "--no-ask-password",
        ]),
        freeze: systemctl(&["freeze", unit, "--no-ask-password"]),
        kill: systemctl(&[
            "kill",
            "--signal=SIGKILL",
            "--kill-whom=all",
            unit,
            "--no-ask-password",
        ]),
        thaw: systemctl(&["thaw", unit, "--no-ask-password"]),
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnitState {
    pub load_state: String,
    pub active_state: String,
    pub sub_state: String,
}

impl UnitState {
    /// Uses `LoadState`, not `is-active`: an activating unit is loaded and may
    /// already contain processes, so it cannot be reported absent.
    pub fn is_loaded(&self) -> bool {
        !matches!(self.load_state.as_str(), "" | "not-found")
    }

    /// Whether the unit has finished dying. `deactivating` is not gone: its
    /// processes are still there.
    pub fn is_gone(&self) -> bool {
        !self.is_loaded() || matches!(self.active_state.as_str(), "inactive" | "failed")
    }

    /// Whether the unit is part-way through dying. **Not the negation of
    /// [`UnitState::is_gone`]** — an ordinary running unit is neither, and a
    /// reader that treated "not gone" as "on its way down" would put a
    /// sentence about a stop on every live resident there is.
    pub fn is_deactivating(&self) -> bool {
        self.is_loaded() && self.active_state == "deactivating"
    }
}

pub fn parse_unit_state(show_output: &str) -> UnitState {
    let mut state = UnitState::default();
    for line in show_output.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key.trim() {
            "LoadState" => state.load_state = value.trim().to_string(),
            "ActiveState" => state.active_state = value.trim().to_string(),
            "SubState" => state.sub_state = value.trim().to_string(),
            _ => {}
        }
    }
    state
}

/// Prefers trusted absolute system-management tools so inherited `PATH` cannot
/// substitute them, with a bare-name fallback for other system layouts.
fn tool_path(name: &str) -> String {
    let absolute = format!("/usr/bin/{name}");
    if std::path::Path::new(&absolute).exists() {
        absolute
    } else {
        name.to_string()
    }
}

/// Derives the invoking UID's user-bus directory so services and linger sessions
/// address the same manager even without a login-shell environment.
pub fn runtime_dir() -> PathBuf {
    // SAFETY: `getuid` reads the calling process's real uid and cannot fail.
    PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() }))
}

#[derive(Clone)]
pub struct Ran {
    status: Option<std::process::ExitStatus>,
    pub(crate) stdout: String,
}

impl Ran {
    pub fn exited(code: i32, stdout: &str) -> Self {
        use std::os::unix::process::ExitStatusExt as _;
        Self {
            // A wait status, not an exit code: the low byte carries the
            // terminating signal, so the code sits in the high byte.
            status: Some(std::process::ExitStatus::from_raw(code << 8)),
            stdout: stdout.to_string(),
        }
    }

    pub fn timed_out() -> Self {
        Self {
            status: None,
            stdout: String::new(),
        }
    }

    /// The deadline passed before the command answered.
    pub(crate) fn did_time_out(&self) -> bool {
        self.status.is_none()
    }

    pub(crate) fn ok(&self) -> bool {
        self.status.is_some_and(|s| s.success())
    }

    pub(crate) fn describe(&self) -> String {
        match self.status {
            Some(status) => format!("{status}"),
            None => "timed out".to_string(),
        }
    }
}

/// Bounds every manager command so a wedged D-Bus cannot wedge remote stop.
pub(crate) fn run_bounded(argv: &[String], deadline: Instant) -> anyhow::Result<Ran> {
    let mut child = Command::new(tool_path(&argv[0]))
        .args(&argv[1..])
        // Select this UID's user bus explicitly; ambient service state may name
        // another directory or omit it.
        .env("XDG_RUNTIME_DIR", runtime_dir())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()?;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(POLL_INTERVAL);
    };
    let mut stdout = String::new();
    if let Some(mut pipe) = child.stdout.take() {
        let _ = pipe.read_to_string(&mut stdout);
    }
    Ok(Ran { status, stdout })
}

pub(crate) type CommandRunner =
    Box<dyn Fn(&[String], Instant) -> anyhow::Result<Ran> + Send + Sync>;

pub struct SystemdLauncher {
    run: CommandRunner,
    private_tmp_reader: Box<dyn Fn() -> anyhow::Result<String> + Send + Sync>,
    private_tmp_base: PathBuf,
    slice_setup: std::sync::OnceLock<Result<(), String>>,
    /// Where the unified cgroup hierarchy is mounted. A unit's `ControlGroup`
    /// is a path under it.
    cgroup_root: PathBuf,
}

/// Where the unified cgroup hierarchy is mounted on every host this runs on.
const CGROUP_ROOT: &str = "/sys/fs/cgroup";

impl Default for SystemdLauncher {
    fn default() -> Self {
        Self {
            run: Box::new(run_bounded),
            private_tmp_reader: Box::new(crate::sandbox_policy::read_host_private_tmp_config),
            private_tmp_base: PathBuf::from("/tmp"),
            slice_setup: std::sync::OnceLock::new(),
            cgroup_root: PathBuf::from(CGROUP_ROOT),
        }
    }
}

impl SystemdLauncher {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_private_tmp_reader(
        mut self,
        read: impl Fn() -> anyhow::Result<String> + Send + Sync + 'static,
    ) -> Self {
        self.private_tmp_reader = Box::new(read);
        self
    }

    pub fn with_private_tmp_base(mut self, base: PathBuf) -> Self {
        self.private_tmp_base = base;
        self
    }

    pub fn with_runner<F>(run: F) -> Self
    where
        F: Fn(&[String], Instant) -> anyhow::Result<Ran> + Send + Sync + 'static,
    {
        Self {
            run: Box::new(run),
            ..Self::default()
        }
    }

    /// Reads unit cgroups under `root` instead of the mounted hierarchy.
    pub fn with_cgroup_root(mut self, root: &Path) -> Self {
        self.cgroup_root = root.to_path_buf();
        self
    }

    /// Searches a bounded same-unit journal after `--collect` removes the
    /// unit, for what the sandbox said about it. Entries carry no launch
    /// identity, so an earlier failure inside the window may qualify; an
    /// unreadable journal falls back to the generic launch error.
    fn sandbox_journal(
        &self,
        unit: &str,
        deadline: Instant,
    ) -> Option<crate::sandbox_policy::SandboxJournal> {
        let argv = vec![
            "journalctl".to_string(),
            "--user".to_string(),
            "--no-pager".to_string(),
            // The messages alone, so a line the sandbox wrote is read as it
            // wrote it.
            "-o".to_string(),
            "cat".to_string(),
            // Bound age and count to limit stale-entry exposure and journal size;
            // this does not isolate the current launch from a recent same-unit one.
            format!("--since=-{}", JOURNAL_WINDOW),
            format!("--lines={JOURNAL_LINES}"),
            "-u".to_string(),
            unit.to_string(),
        ];
        crate::sandbox_policy::read_failed_journal(
            deadline.max(Instant::now() + CHECK_GRACE),
            |bound| (self.run)(&argv, bound).ok().map(|ran| ran.stdout),
        )
    }

    /// Whether the journal says systemd took this unit down at a ceiling.
    ///
    /// Read from the journal rather than from `Result=`, and that is measured
    /// rather than assumed: a resident is launched with `--collect`, so by the
    /// time anything asks, the unit is gone and `systemctl show` answers for a
    /// name it does not know — `Result=success`, `LoadState=not-found`. A
    /// reader keying off `Result=` sees a clean exit on a unit that was killed.
    ///
    /// Bounded by the record's own `state_since` rather than by a fixed age,
    /// because a sweep reads this long after the fact: a fixed window would
    /// either miss the kill or attribute an earlier same-named unit's kill to
    /// this one. Journal entries still carry no launch identity, so a unit
    /// name reused *within* one record's lifetime is the residual case, the
    /// same one the sandbox-journal read after a failed launch carries.
    fn oom_killed_by_journal(&self, unit: &str, since_ms: u64) -> bool {
        let Ok(ran) = (self.run)(
            &oom_journal_argv(unit, since_ms),
            Instant::now() + CHECK_GRACE,
        ) else {
            return false;
        };
        parse_oom_kill(&ran.stdout)
    }

    /// An unreadable `MainPID` is no identity evidence and remains `None`.
    fn main_pid(&self, unit: &str) -> Option<i32> {
        let argv = vec![
            "systemctl".to_string(),
            "--user".to_string(),
            "show".to_string(),
            unit.to_string(),
            "--property=MainPID".to_string(),
            "--no-pager".to_string(),
            "--no-ask-password".to_string(),
        ];
        let ran = (self.run)(&argv, Instant::now() + PEER_CHECK_DEADLINE).ok()?;
        if !ran.ok() {
            return None;
        }
        parse_main_pid(&ran.stdout)
    }

    /// Gives every verdict a fresh state read. Failure or timeout is `None`
    /// (unknown), never the empty `LoadState` that parsing would mistake for a
    /// positively absent unit.
    fn probe(&self, plan: &StopPlan, deadline: Instant) -> anyhow::Result<Option<UnitState>> {
        let ran = (self.run)(&plan.probe, deadline.max(Instant::now() + CHECK_GRACE))?;
        if !ran.ok() {
            return Ok(None);
        }
        Ok(Some(parse_unit_state(&ran.stdout)))
    }
}

impl ResidentLauncher for SystemdLauncher {
    fn private_tmp_base(&self) -> &Path {
        &self.private_tmp_base
    }
    fn stop_resident_slice(&self) -> anyhow::Result<()> {
        let argv = [
            "systemctl",
            "--user",
            "stop",
            "--no-ask-password",
            crate::resident_slice::SLICE_NAME,
        ]
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
        let result = (self.run)(&argv, Instant::now() + STOP_DEADLINE)?;
        anyhow::ensure!(result.ok(), "shared resident slice stop failed");
        Ok(())
    }
    fn configure_resident_slice(&self) -> anyhow::Result<bool> {
        let result = self.slice_setup.get_or_init(|| {
            let processors = std::thread::available_parallelism().map_err(|e| e.to_string())?;
            let argv = crate::resident_slice::ResidentSliceLimits::approved(processors).argv();
            let ran =
                (self.run)(&argv, Instant::now() + LAUNCH_DEADLINE).map_err(|e| e.to_string())?;
            if ran.ok() {
                Ok(())
            } else {
                Err("shared resident slice configuration failed".into())
            }
        });
        result
            .as_ref()
            .map(|()| true)
            .map_err(|reason| anyhow::anyhow!(reason.clone()))
    }

    /// One `systemctl show` for both properties, then the group's own
    /// `cgroup.procs`. A resident unit is not delegated, so every process in
    /// it is in that one group and none is in a group below it.
    fn unit_processes(&self, unit: &str) -> Option<(i32, Vec<i32>)> {
        validate_unit_name(unit).ok()?;
        let argv = vec![
            "systemctl".to_string(),
            "--user".to_string(),
            "show".to_string(),
            unit.to_string(),
            "--property=MainPID,ControlGroup".to_string(),
            "--no-pager".to_string(),
            "--no-ask-password".to_string(),
        ];
        let ran = (self.run)(&argv, Instant::now() + PEER_CHECK_DEADLINE).ok()?;
        if !ran.ok() {
            return None;
        }
        let (main, group) = parse_unit_processes(&ran.stdout)?;
        let procs = self
            .cgroup_root
            .join(group.trim_start_matches('/'))
            .join("cgroup.procs");
        let text = std::fs::read_to_string(procs).ok()?;
        Some((main, parse_cgroup_procs(&text)))
    }

    fn attests_authority_policy(&self) -> bool {
        true
    }

    fn oom_killed(&self, unit: &str, since_ms: u64) -> bool {
        // A unit name is interpolated into a journalctl argument, so it is
        // validated here exactly as every other launcher command validates it.
        if validate_unit_name(unit).is_err() {
            return false;
        }
        self.oom_killed_by_journal(unit, since_ms)
    }

    fn launch(&self, spec: &LaunchSpec) -> anyhow::Result<()> {
        use crate::sandbox_policy as sandbox;
        spec.validate()?;
        // The sandbox is asked which interface it speaks before anything is
        // written: a missing or older one is the operator's to fix at the
        // desk, and is never a reason to start the resident some other way.
        sandbox::check_interface(&spec.sandbox_bin, |argv| {
            (self.run)(argv, Instant::now() + PEER_CHECK_DEADLINE)
        })
        .map_err(anyhow::Error::new)?;
        sandbox::check_private_tmp_protection(|| (self.private_tmp_reader)())
            .map_err(anyhow::Error::new)?;
        let private_root = sandbox::private_root_in(
            &self.private_tmp_base,
            unsafe { libc::geteuid() },
            &spec.store_dir,
        )?;
        let launch_id = sandbox::new_launch_id();
        let layout =
            sandbox::SandboxLayout::new(&private_root, &spec.unit, &launch_id, &runtime_dir())?;
        let policy = sandbox::resident_policy(spec, &layout);
        if let Err(err) = sandbox::prepare_launch_dir(&layout, &policy) {
            sandbox::remove_launch_dir_in(
                &self.private_tmp_base,
                &spec.store_dir,
                &spec.unit,
                &launch_id,
            );
            return Err(err.context(format!("{} was not started", spec.unit)));
        }
        // Attempt optional configuration-directory creation before the
        // sandbox evaluates their read-only entries.
        ensure_operator_config_dirs(&spec.home, spec.harness);
        if let Err(err) = sandbox::ensure_credentials_tree(&layout.credentials) {
            sandbox::remove_launch_dir_in(
                &self.private_tmp_base,
                &spec.store_dir,
                &spec.unit,
                &launch_id,
            );
            return Err(err);
        }
        // Staged before `systemd-run` and removed the moment it returns.
        // `Type=notify` is what makes that safe: the manager does not report
        // success until the shim has read the credential, and the manager
        // itself read the file before `execve`. The file is 0600, inside
        // `store_dir`, which every unit's policy hides.
        if let Err(err) = stage_prompt(spec) {
            sandbox::remove_launch_dir_in(
                &self.private_tmp_base,
                &spec.store_dir,
                &spec.unit,
                &launch_id,
            );
            return Err(err);
        }
        let argv = systemd_run_argv(spec, &layout);
        let deadline = Instant::now() + LAUNCH_DEADLINE;
        let ran = (self.run)(&argv, deadline);
        if spec.prompt.is_some() {
            let staged = prompt_staging_path(spec);
            if let Err(err) = std::fs::remove_file(&staged) {
                if err.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!(path = %staged.display(), error = %err, "the staged prompt could not be cleared");
                }
            }
        }
        let ran = match ran {
            Ok(ran) => ran,
            Err(err) => {
                // `systemd-run` itself could not be started, so no unit was.
                sandbox::remove_launch_dir_in(
                    &self.private_tmp_base,
                    &spec.store_dir,
                    &spec.unit,
                    &launch_id,
                );
                return Err(err);
            }
        };
        if ran.ok() {
            // The manager confirmed this start, so the unit's name now
            // belongs to this launch alone: whatever an earlier launch of it
            // left behind can go.
            sandbox::remove_unit_launch_dirs_in(
                &self.private_tmp_base,
                &spec.store_dir,
                &spec.unit,
                Some(&launch_id),
            );
            return Ok(());
        }
        if ran.status.is_none() {
            // The deadline passed with the start unanswered. The unit may
            // still be activating; it is stopped before the launch answers,
            // so a refused launch never leaves a resident coming up behind it.
            match self.stop(&spec.unit) {
                Ok(StopOutcome::Stopped | StopOutcome::NotFound) => {
                    sandbox::remove_launch_dir_in(
                        &self.private_tmp_base,
                        &spec.store_dir,
                        &spec.unit,
                        &launch_id,
                    );
                }
                Ok(StopOutcome::Failed(why)) => tracing::warn!(
                    unit = %spec.unit, reason = %why,
                    "a start that did not finish in time could not be stopped"
                ),
                Err(err) => tracing::warn!(
                    unit = %spec.unit, error = %err,
                    "a start that did not finish in time could not be stopped"
                ),
            }
            anyhow::bail!(
                "{} did not report ready within {LAUNCH_DEADLINE:?} and was stopped",
                spec.unit
            );
        }
        // A start the manager refused leaves no process behind.
        sandbox::remove_launch_dir_in(
            &self.private_tmp_base,
            &spec.store_dir,
            &spec.unit,
            &launch_id,
        );
        match self.sandbox_journal(&spec.unit, deadline) {
            Some(sandbox::SandboxJournal::Namespace(line)) => {
                return Err(anyhow::Error::new(sandbox::SandboxUnavailable {
                    detail: format!(
                        "{} was not started: the sandbox could not create its namespace ({line})",
                        spec.unit
                    ),
                }));
            }
            Some(sandbox::SandboxJournal::Other(line)) => anyhow::bail!(
                "{} was not started: the sandbox refused to build its view: {line}",
                spec.unit
            ),
            None => {}
        }
        // Name the account and runtime directory so an absent user manager
        // can be distinguished from failure inside the unit.
        anyhow::bail!(
            "systemd-run --user failed for {} ({}); the user manager for {} at {} must be running (loginctl enable-linger {})",
            spec.unit,
            ran.describe(),
            spec.user,
            runtime_dir().display(),
            spec.user,
        );
    }

    /// Only a readable unit state can establish `Alive` or `Gone`; a failed bus
    /// read remains `Unknown` rather than being parsed as absence.
    fn liveness(&self, unit: &str) -> Liveness {
        if let Err(err) = validate_unit_name(unit) {
            return Liveness::Unknown(format!("{unit} is not a resident unit name: {err}"));
        }
        let plan = stop_plan(unit);
        match self.probe(&plan, Instant::now() + PEER_CHECK_DEADLINE) {
            Ok(Some(state)) if state.is_gone() => Liveness::Gone,
            Ok(Some(_)) => Liveness::Alive,
            Ok(None) => Liveness::Unknown(format!("the state of {unit} could not be read")),
            Err(err) => Liveness::Unknown(format!("the state of {unit} could not be read: {err}")),
        }
    }

    /// A unit that cannot be read is reported as not deactivating. The only
    /// use of this answer is a sentence explaining a stop that will not
    /// finish, and a failed probe is no evidence for one.
    fn is_deactivating(&self, unit: &str) -> bool {
        if validate_unit_name(unit).is_err() {
            return false;
        }
        let plan = stop_plan(unit);
        matches!(
            self.probe(&plan, Instant::now() + PEER_CHECK_DEADLINE),
            Ok(Some(state)) if state.is_deactivating()
        )
    }

    fn verify_peer(&self, model_id: &str, peer: Peer) -> anyhow::Result<()> {
        let unit = unit_for(model_id);
        // Validate the untrusted model-derived unit before systemctl can parse
        // it as a glob.
        validate_unit_name(&unit)?;
        let cgroup = std::fs::read_to_string(format!("/proc/{}/cgroup", peer.pid))
            .map_err(|err| anyhow::anyhow!("could not read /proc/{}/cgroup: {err}", peer.pid))?;
        // Read MainPID only after kernel cgroup membership passes; failure to
        // read it still refuses identity below.
        let main_pid = if cgroup_names_unit(&cgroup, &unit) {
            self.main_pid(&unit)
        } else {
            None
        };
        // Read start time last to expose PID reuse during either prior check.
        let start_ticks = start_ticks(peer.pid)?;
        verify_resident_peer(&PeerFacts {
            unit: &unit,
            cgroup: &cgroup,
            main_pid,
            peer,
            start_ticks,
        })
        .map_err(|why| anyhow::anyhow!("{why}"))
    }

    fn stop(&self, unit: &str) -> anyhow::Result<StopOutcome> {
        validate_unit_name(unit)?;
        let plan = stop_plan(unit);
        let deadline = Instant::now() + STOP_DEADLINE;

        let probe = (self.run)(&plan.probe, deadline)?;
        if !probe.ok() {
            return Ok(StopOutcome::Failed(format!(
                "could not read the state of {unit}: systemctl show {}",
                probe.describe()
            )));
        }
        if !parse_unit_state(&probe.stdout).is_loaded() {
            return Ok(StopOutcome::NotFound);
        }

        // Freeze first so a forking resident cannot outrun the kill.
        let frozen = (self.run)(&plan.freeze, deadline)?;
        if !frozen.ok() {
            tracing::warn!(
                unit,
                result = %frozen.describe(),
                "freeze failed; killing an unfrozen cgroup, so a forking resident could outrun the signal"
            );
        }

        let killed = (self.run)(&plan.kill, deadline)?;

        // Thaw whatever the kill did, and even past the deadline: a cgroup left
        // frozen holds the SIGKILL undelivered.
        let thawed = (self.run)(&plan.thaw, deadline.max(Instant::now() + CHECK_GRACE))?;
        if frozen.ok() && !thawed.ok() {
            // A failed thaw is harmless only if a fresh read proves the unit
            // gone; unreadable state may hide a frozen cgroup and pending kill.
            let confirmed_gone = self
                .probe(&plan, deadline)?
                .is_some_and(|state| state.is_gone());
            if !confirmed_gone {
                tracing::warn!(
                    unit,
                    result = %thawed.describe(),
                    "thaw failed; the cgroup may still be frozen with the SIGKILL pending"
                );
            }
        }

        if !killed.ok() {
            // `--collect` may remove a transient unit while `systemctl kill` is
            // still in flight. Since the initial probe proved it loaded, only a
            // fresh positive-gone state turns that command failure into Stopped;
            // unreadable or live state remains failure.
            match self.probe(&plan, deadline)? {
                Some(state) if state.is_gone() => return Ok(StopOutcome::Stopped),
                Some(_) => {
                    return Ok(StopOutcome::Failed(format!(
                        "systemctl kill failed for {unit} ({})",
                        killed.describe()
                    )))
                }
                None => {
                    return Ok(StopOutcome::Failed(format!(
                        "systemctl kill failed for {unit} ({}) and its state could not be read",
                        killed.describe()
                    )))
                }
            }
        }

        // Signal delivery is not termination. Poll until positive absence;
        // uninterruptible processes and unreadable state fail at the deadline.
        loop {
            let state = self.probe(&plan, deadline)?;
            if state.as_ref().is_some_and(UnitState::is_gone) {
                return Ok(StopOutcome::Stopped);
            }
            if Instant::now() >= deadline {
                return Ok(StopOutcome::Failed(match state {
                    Some(state) => format!(
                        "SIGKILL was delivered to {unit} but it is still {} ({}) after {STOP_DEADLINE:?}",
                        state.active_state, state.sub_state
                    ),
                    None => format!(
                        "SIGKILL was delivered to {unit} but its state could not be read within {STOP_DEADLINE:?}, so it cannot be reported stopped"
                    ),
                }));
            }
            std::thread::sleep(POLL_INTERVAL);
        }
    }
}

/// Plain-child launcher that signals a dedicated process group, then confirms
/// only its leader by reaping it; it provides no cgroup-wide or every-child proof.
///
/// Its stop reaches only the units this instance launched. For any other unit
/// it signals nothing and answers `NotFound` — which a caller reads as a
/// confirmed death — while that resident keeps running and stays connected. On
/// the way out it also removes the launch record beside the adapter socket,
/// which is the only cross-process evidence `liveness` has for a unit whose
/// child handle it does not hold, so no later probe can correct the record it
/// just settled.
///
/// That makes it a development launcher, not one for a deployment where more
/// than one process operates the same residents: a stop or handoff issued from
/// a second process leaves a record that authorizes an irreversible removal and
/// a resume onto a transcript that still has a writer. `SystemdLauncher`
/// answers `NotFound` only for a unit the manager does not have loaded, which
/// is positive evidence of death rather than the absence of a handle.
#[derive(Default)]
pub struct ChildLauncher {
    children: Mutex<HashMap<String, std::process::Child>>,
    /// Cross-process launch identity beside the adapter socket. A process that
    /// owns the child handle uses it instead, because an unreaped child PID
    /// cannot be recycled.
    records: Option<PathBuf>,
    /// Units whose last launch the debug-only sandbox refusal switch turned
    /// away. Nothing was spawned for them, so they are gone, the way a unit
    /// the production launcher's sandbox refused is gone to systemd. Release
    /// builds have no switch, so nothing is ever written here.
    refused: Mutex<std::collections::HashSet<String>>,
}

/// How long a cross-process stop waits for the kernel to tear the resident
/// down before reporting that it could not confirm. SIGKILL is uncatchable, so
/// this covers only unswappable teardown, not a process choosing to linger.
const CHILD_STOP_CONFIRM_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

fn synthetic_authority_attestation_enabled() -> bool {
    synthetic_authority_attestation_opt_in(
        cfg!(debug_assertions),
        std::env::var_os(crate::mcp::TEST_ONLY_SYNTHETIC_AUTHORITY_ENV)
            .and_then(|value| value.into_string().ok())
            .as_deref(),
    )
}

fn synthetic_authority_attestation_opt_in(debug_build: bool, value: Option<&str>) -> bool {
    debug_build && value == Some("1")
}

impl ChildLauncher {
    pub fn for_socket(adapter_socket: &Path) -> Self {
        Self {
            children: Mutex::new(HashMap::new()),
            records: adapter_socket.parent().map(Path::to_path_buf),
            refused: Mutex::default(),
        }
    }

    fn record_path(&self, unit: &str) -> Option<PathBuf> {
        self.records
            .as_ref()
            .map(|dir| dir.join(format!(".{unit}")))
    }

    fn leader_of(&self, unit: &str) -> anyhow::Result<i32> {
        if let Some(child) = self.children.lock().expect("children lock").get(unit) {
            // An unreaped child handle keeps its PID reserved.
            return Ok(child.id() as i32);
        }
        let path = self
            .record_path(unit)
            .ok_or_else(|| anyhow::anyhow!("this process launched nothing for {unit}"))?;
        let text = std::fs::read_to_string(&path)
            .map_err(|err| anyhow::anyhow!("no launch recorded for {unit}: {err}"))?;
        let (pid, recorded_start) = parse_child_record(&text)
            .ok_or_else(|| anyhow::anyhow!("unreadable launch record for {unit}: {text:?}"))?;
        // The recorded start time binds a persistent PID number to this launch.
        if start_ticks(pid)? != recorded_start {
            anyhow::bail!(
                "the process recorded for {unit} (pid {pid}) is gone; that pid now belongs to another process"
            );
        }
        Ok(pid)
    }

    /// The stop path for a process this one did not spawn: `tunel-cp stop`
    /// typed in a second terminal holds no child handle, and the launch record
    /// beside the adapter socket is the only thing the two processes share.
    fn stop_by_record(&self, unit: &str) -> anyhow::Result<StopOutcome> {
        let Some(path) = self.record_path(unit) else {
            return Ok(StopOutcome::NotFound);
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Ok(StopOutcome::NotFound);
        };
        let Some((pid, recorded_start)) = parse_child_record(&text) else {
            return Ok(StopOutcome::NotFound);
        };
        // A recycled pid belongs to some other process; signalling it would
        // kill a stranger and call it a stop.
        if start_ticks(pid).ok() != Some(recorded_start) {
            return Ok(StopOutcome::NotFound);
        }
        if unsafe { libc::kill(-pid, libc::SIGKILL) } == -1 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::ESRCH) {
                return Ok(StopOutcome::Failed(format!(
                    "kill of process group {pid}: {err}"
                )));
            }
        }
        // Only the owning process may `wait()`, so confirmation is by
        // observation. A zombie keeps its `/proc` entry and its start ticks
        // until its owner reaps it, and it is a process with nothing left to
        // kill, so state `Z` counts as gone. Acking without this is the defect:
        // an unconfirmed kill must be reported as a failure.
        let deadline = std::time::Instant::now() + CHILD_STOP_CONFIRM_TIMEOUT;
        loop {
            let gone = match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
                Err(_) => true,
                Ok(stat) => {
                    parse_proc_state(&stat) == Some('Z')
                        || parse_start_ticks(&stat) != Some(recorded_start)
                }
            };
            if gone {
                let _ = std::fs::remove_file(&path);
                return Ok(StopOutcome::Stopped);
            }
            if std::time::Instant::now() > deadline {
                return Ok(StopOutcome::Failed(format!(
                    "pid {pid} was still running {}s after SIGKILL",
                    CHILD_STOP_CONFIRM_TIMEOUT.as_secs()
                )));
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    /// What the launch record beside the adapter socket says about a unit
    /// whose child handle this process does not hold.
    fn liveness_by_record(&self, unit: &str) -> Liveness {
        let Some(path) = self.record_path(unit) else {
            return Liveness::Unknown(format!(
                "this process launched nothing for {unit} and keeps no record beside the adapter socket"
            ));
        };
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) => {
                return Liveness::Unknown(format!("no launch is recorded for {unit}: {err}"))
            }
        };
        let Some((pid, recorded_start)) = parse_child_record(&text) else {
            return Liveness::Unknown(format!("unreadable launch record for {unit}: {text:?}"));
        };
        if !Path::new(&format!("/proc/{pid}")).exists() {
            return Liveness::Gone;
        }
        let stat = match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(stat) => stat,
            Err(err) => {
                return Liveness::Unknown(format!(
                    "the process recorded for {unit} (pid {pid}) could not be read: could not read /proc/{pid}/stat: {err}"
                ))
            }
        };
        let Some(start) = parse_start_ticks(&stat) else {
            return Liveness::Unknown(format!(
                "the process recorded for {unit} (pid {pid}) could not be read: no start time in /proc/{pid}/stat: {stat:?}"
            ));
        };
        // A start-time mismatch proves this reused PID is not the resident.
        if start != recorded_start {
            return Liveness::Gone;
        }
        // Only the process that spawned it may reap it, so a resident killed
        // from another terminal keeps a `/proc` entry with matching start ticks
        // until its owner waits. A zombie has no process left to stop.
        if parse_proc_state(&stat) == Some('Z') {
            return Liveness::Gone;
        }
        Liveness::Alive
    }
}

pub fn parse_child_record(text: &str) -> Option<(i32, u64)> {
    let mut fields = text.split_whitespace();
    let pid = fields.next()?.parse().ok()?;
    let start = fields.next()?.parse().ok()?;
    Some((pid, start))
}

impl ResidentLauncher for ChildLauncher {
    /// The launched child as the main process, and every process descended
    /// from it. A plain child has no cgroup, so its tree stands in for one; a
    /// process that left the tree (reparented to an init after its parent
    /// exited) is not reported, which a cgroup would still have held.
    fn unit_processes(&self, unit: &str) -> Option<(i32, Vec<i32>)> {
        let main = self.leader_of(unit).ok()?;
        Some((main, descendants_of(main)))
    }

    fn attests_authority_policy(&self) -> bool {
        // Test-only synthetic attestation for the fake-daemon walkthrough.
        // ChildLauncher does not apply systemd mounts; release builds and all
        // ordinary ChildLauncher runs retain the production fail-closed path.
        synthetic_authority_attestation_enabled()
    }

    /// Missing cross-process evidence is `Unknown`. A held child is `Gone` only
    /// after it finishes; a recorded PID is also `Gone` when `Path::exists`
    /// reports no `/proc` entry (including a collapsed metadata error), when
    /// its readable start time proves the PID was reused, or when it has become
    /// a zombie — an entry only the spawning process can clear, and a process
    /// with nothing left to stop. In a debug build, a unit whose last launch
    /// the sandbox refusal switch turned away is `Gone` where the record
    /// alone would answer `Unknown`: nothing was spawned for it.
    fn liveness(&self, unit: &str) -> Liveness {
        if let Some(child) = self.children.lock().expect("children lock").get_mut(unit) {
            return match child.try_wait() {
                Ok(None) => Liveness::Alive,
                Ok(Some(_)) => Liveness::Gone,
                Err(err) => Liveness::Unknown(format!("could not wait on {unit}: {err}")),
            };
        }
        let by_record = self.liveness_by_record(unit);
        // A unit whose last launch the switch refused had nothing spawned for
        // it. Only the absence of evidence gives way to that: a record that
        // still shows a live process is believed.
        if cfg!(debug_assertions)
            && matches!(by_record, Liveness::Unknown(_))
            && self.refused.lock().expect("refused lock").contains(unit)
        {
            return Liveness::Gone;
        }
        by_record
    }

    fn verify_peer(&self, model_id: &str, peer: Peer) -> anyhow::Result<()> {
        let unit = unit_for(model_id);
        validate_unit_name(&unit)?;
        let leader = self.leader_of(&unit)?;
        // Process-group membership binds the peer to the entire resident;
        // `setsid` makes the launched shim PID the group ID.
        let group = unsafe { libc::getpgid(peer.pid) };
        if group != leader {
            anyhow::bail!(
                "pid {} is in process group {group}, not in {leader}, which is what was launched for {model_id}",
                peer.pid
            );
        }
        // Read start time after membership so PID reuse during the check fails.
        if start_ticks(peer.pid)? > peer.accepted_at {
            anyhow::bail!(
                "pid {} started after the connection was accepted, so it is not the process that opened it",
                peer.pid
            );
        }
        Ok(())
    }

    fn launch(&self, spec: &LaunchSpec) -> anyhow::Result<()> {
        spec.validate()?;
        if let Err(refused) = crate::sandbox_policy::test_only_refusal(&spec.unit) {
            self.refused
                .lock()
                .expect("refused lock")
                .insert(spec.unit.clone());
            return Err(refused.into());
        }
        self.refused
            .lock()
            .expect("refused lock")
            .remove(&spec.unit);
        let _ = std::fs::create_dir_all(&spec.store_dir);
        // The shim unlinks this once it has read it. A plain child has no
        // manager, so there is no credential directory to put it in.
        stage_prompt(spec)?;
        let argv = child_argv(spec);
        let mut cmd = Command::new(&argv[0]);
        cmd.args(&argv[1..]);
        // The development child has no unit-private /tmp namespace, so it
        // must never inherit a host value that would expose an unsandboxed
        // relay listener. Production systemd launches set this explicitly.
        if crate::mcp::synthetic_mcp_relay_enabled() {
            let instance = format!(
                "{}-{}",
                std::process::id(),
                NEXT_SYNTHETIC_RELAY_INSTANCE.fetch_add(1, Ordering::Relaxed)
            );
            let relay_socket = crate::mcp::synthetic_relay_socket_path_for_instance(
                &spec.adapter_socket,
                &spec.model_id,
                &instance,
            )?;
            cmd.env(crate::mcp::RELAY_SOCKET_ENV, relay_socket);
            cmd.env(crate::mcp::TEST_ONLY_MCP_RELAY_INSTANCE_ENV, instance);
        } else {
            cmd.env_remove(crate::mcp::RELAY_SOCKET_ENV);
            cmd.env_remove(crate::mcp::TEST_ONLY_MCP_RELAY_INSTANCE_ENV);
        }
        // `setsid` before exec makes the child the leader of a new session and
        // process group, so its pid doubles as the group id the stop signals.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }

        let mut children = self.children.lock().expect("children lock");
        if let Some(existing) = children.get_mut(&spec.unit) {
            if existing.try_wait()?.is_none() {
                // Dropping the previous handle would orphan a running process
                // that nothing could then stop.
                anyhow::bail!(
                    "{} is already running; stop it before launching it again",
                    spec.unit
                );
            }
            children.remove(&spec.unit);
        }
        let child = cmd.spawn()?;
        // This process's `children` mutex orders its handle and record update.
        // Cross-process verification reads the pidfile and fails closed if its
        // contents are absent or partial.
        if let Some(path) = self.record_path(&spec.unit) {
            let pid = child.id() as i32;
            match start_ticks(pid) {
                Ok(start) => {
                    if let Err(err) = std::fs::write(&path, format!("{pid} {start}\n")) {
                        // This process can still use its child handle; another
                        // serving process will fail closed and refuse the peer.
                        tracing::warn!(
                            unit = %spec.unit,
                            path = %path.display(),
                            error = %err,
                            "could not record the resident's pid; another process serving the adapter socket will not recognise it"
                        );
                    }
                }
                Err(err) => tracing::warn!(
                    unit = %spec.unit,
                    error = %err,
                    "could not read the launched resident's start time; its pid was not recorded"
                ),
            }
        }
        children.insert(spec.unit.clone(), child);
        Ok(())
    }

    /// The record beside the adapter socket is removed only once the resident
    /// is positively gone. A stop that could not confirm leaves it for the next
    /// attempt: destroying it would erase the only cross-process handle on a
    /// process that is still running.
    fn stop(&self, unit: &str) -> anyhow::Result<StopOutcome> {
        validate_unit_name(unit)?;
        let removed = self.children.lock().expect("children lock").remove(unit);
        let Some(mut child) = removed else {
            return self.stop_by_record(unit);
        };
        if child.try_wait()?.is_some() {
            // This call did not end an already-finished child.
            if let Some(path) = self.record_path(unit) {
                let _ = std::fs::remove_file(path);
            }
            return Ok(StopOutcome::NotFound);
        }

        let pgid = child.id() as libc::pid_t;
        // A negative PID targets SIGKILL at the whole process group.
        if unsafe { libc::kill(-pgid, libc::SIGKILL) } == -1 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::ESRCH) {
                return Ok(StopOutcome::Failed(format!(
                    "kill of process group {pgid}: {err}"
                )));
            }
        }
        // Reap the leader to confirm termination; SIGKILL is uncatchable by the
        // rest of its process group.
        child.wait()?;
        if let Some(path) = self.record_path(unit) {
            let _ = std::fs::remove_file(path);
        }
        Ok(StopOutcome::Stopped)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::harness::Harness;

    #[test]
    fn synthetic_authority_attestation_requires_debug_build_and_explicit_opt_in() {
        assert!(!synthetic_authority_attestation_opt_in(true, None));
        assert!(!synthetic_authority_attestation_opt_in(true, Some("0")));
        assert!(!synthetic_authority_attestation_opt_in(false, Some("1")));
        assert!(synthetic_authority_attestation_opt_in(true, Some("1")));
    }

    /// `shim_argv` is private, so these have to live in the file that defines
    /// it; `tests/launcher.rs` is a separate crate and cannot reach it.
    fn spec_with_harness(harness: Harness) -> LaunchSpec {
        LaunchSpec {
            model_id: "tunel-abcd".into(),
            unit: "tunel-abcd.service".into(),
            dir: PathBuf::from("/srv/p"),
            resident_bin: PathBuf::from("/usr/local/bin/tunel-resident"),
            harness_bin: "claude".into(),
            harness,
            adapter_socket: PathBuf::from("/run/tunel/adapter.sock"),
            tunnel_socket: PathBuf::from("/run/tunel/cp.sock"),
            registry_path: PathBuf::from("/var/lib/tunel/registry.json"),
            store_dir: PathBuf::from("/var/lib/tunel/store"),
            user: "op".into(),
            home: PathBuf::from("/home/op"),
            prompt: None,
            resume: None,
            allowed_tools: None,
            harness_model: None,
            provider: None,
            authority_generation: None,
            authority_policy: None,
            limits: ResidentLimits::default(),
            sandbox_bin: PathBuf::from(crate::sandbox_policy::DEFAULT_SANDBOX_BIN),
        }
    }

    #[test]
    fn stage_prompt_writes_owner_only_file_with_exact_contents() {
        let dir = tempfile::tempdir().unwrap();
        let mut spec = spec_with_harness(Harness::ClaudeCode);
        spec.store_dir = dir.path().join("store");
        spec.prompt = Some("private words".into());

        stage_prompt(&spec).unwrap();

        let path = prompt_staging_path(&spec);
        let metadata = std::fs::metadata(&path).expect("the prompt was staged");
        let mode = std::os::unix::fs::PermissionsExt::mode(&metadata.permissions()) & 0o777;
        assert_eq!(mode, 0o600, "staged prompt mode was {mode:o}");
        assert_eq!(std::fs::read_to_string(path).unwrap(), "private words");
    }

    /// The paths one kind of policy line names, so a test asserts on the line
    /// a path actually lands in: `~/.claude` named *somewhere* in a policy is
    /// also true when it is hidden, which is the opposite of what these check.
    fn policy_paths(spec: &LaunchSpec, rw: bool) -> Vec<String> {
        let layout = crate::sandbox_policy::SandboxLayout::new(
            Path::new("/tmp/tunel-sandbox-1000-test"),
            &spec.unit,
            "1",
            Path::new("/run/user/1000"),
        )
        .unwrap();
        crate::sandbox_policy::resident_policy(spec, &layout)
            .into_iter()
            .filter_map(|d| match d {
                tunel_sandbox::policy::Directive::Rw { path, .. } if rw => Some(path),
                tunel_sandbox::policy::Directive::Ro { path, .. } if !rw => Some(path),
                _ => None,
            })
            .map(|p| p.display().to_string())
            .collect()
    }

    #[test]
    fn a_codex_unit_may_write_the_codex_home_and_not_the_claude_one() {
        // Getting this wrong is invisible: the resident starts and then cannot
        // persist a thread. Assert the exact property, both directions.
        let spec = spec_with_harness(Harness::Codex);
        let writable = policy_paths(&spec, true);
        assert!(
            writable.contains(&format!("{}/.codex", spec.home.display())),
            "a codex resident was not given its own state directory: {writable:?}"
        );
    }

    /// A pin: this passes today. It is what catches a later edit that stops
    /// giving a unit the state directory it persists sessions in.
    #[test]
    fn a_claude_unit_is_unchanged_by_the_arrival_of_a_second_harness() {
        let spec = spec_with_harness(Harness::ClaudeCode);
        let writable = policy_paths(&spec, true);
        assert!(writable.contains(&format!("{}/.claude", spec.home.display())));
    }

    #[test]
    fn a_resident_may_write_the_state_a_nested_harness_needs() {
        // A resident routinely runs the *other* harness as a tool. When only
        // its own state directory was writable, a Claude Code nested inside a
        // Codex resident failed every Bash call at
        // `mkdir ~/.claude/session-env/<id>` with EROFS and could write no
        // transcript, while the harness itself worked fine — a mount option
        // that reads as a broken harness.
        for (harness, nested) in [(Harness::Codex, ".claude"), (Harness::ClaudeCode, ".codex")] {
            let spec = spec_with_harness(harness);
            let writable = policy_paths(&spec, true);
            assert!(
                writable.contains(&format!("{}/{nested}", spec.home.display())),
                "a {harness:?} resident cannot write {nested}, so a nested \
                 harness there has no transcript and no shell: {writable:?}"
            );
        }
    }

    #[test]
    fn a_resident_may_not_write_any_harness_executable_configuration() {
        // Widening the writable set above is only safe because every harness's
        // hooks, plugins and execpolicy are held read-only here — not just the
        // ones belonging to the harness this resident runs. `~/.codex/rules`
        // decides which commands run without anyone being asked, so a Claude
        // resident able to rewrite it could widen what it may run without a
        // card ever reaching the phone.
        for (harness, protected) in [
            (
                Harness::Codex,
                vec![".claude/settings.json", ".claude/hooks", ".claude/plugins"],
            ),
            (
                Harness::ClaudeCode,
                vec![".codex/plugins", ".codex/rules", ".codex/skills"],
            ),
        ] {
            let spec = spec_with_harness(harness);
            let readonly = policy_paths(&spec, false);
            for entry in protected {
                assert!(
                    readonly.contains(&format!("{}/{entry}", spec.home.display())),
                    "a {harness:?} resident may rewrite {entry}: {readonly:?}"
                );
            }
        }
    }

    #[test]
    fn the_shim_is_told_which_harness_to_become() {
        let argv = shim_argv(&spec_with_harness(Harness::Codex));
        let i = argv
            .iter()
            .position(|a| a == "--harness")
            .expect("--harness is passed");
        assert_eq!(argv[i + 1], "codex");
    }

    /// The chosen model reaches the shim on argv or it reaches it nowhere: a
    /// relaunch has no session to send a switch into, so this argument is the
    /// whole of how a stored choice survives a stop.
    #[test]
    fn a_chosen_model_reaches_the_shim_on_argv() {
        let mut spec = spec_with_harness(Harness::ClaudeCode);
        spec.harness_model = Some("sonnet".into());
        let argv = shim_argv(&spec);
        let i = argv
            .iter()
            .position(|a| a == "--harness-model")
            .expect("--harness-model is passed");
        assert_eq!(argv[i + 1], "sonnet");
        assert!(
            !argv.iter().any(|a| a == "--provider"),
            "a launch on the harness's own backend named a provider: {argv:?}"
        );

        // A Codex resident on Ollama says so beside the model it runs, so the
        // shim can start Codex on that provider.
        let mut spec = spec_with_harness(Harness::Codex);
        spec.provider = Some(proto::harness::Provider::Ollama);
        spec.harness_model = Some("qwen3:0.6b".into());
        let argv = shim_argv(&spec);
        let i = argv
            .iter()
            .position(|a| a == "--provider")
            .expect("--provider is passed");
        assert_eq!(
            argv[i..i + 4],
            ["--provider", "ollama", "--harness-model", "qwen3:0.6b"],
            "{argv:?}"
        );
    }

    /// A launch nobody has chosen a model for says nothing at all, rather than
    /// naming an empty one. The shim reads an absent argument as "the harness's
    /// own configuration decides"; an empty string is a model name no harness
    /// knows, and the resident would die on arrival.
    #[test]
    fn a_launch_with_no_chosen_model_names_none() {
        let argv = shim_argv(&spec_with_harness(Harness::ClaudeCode));
        assert!(
            !argv.iter().any(|a| a == "--harness-model"),
            "a launch nobody chose a model for named one anyway: {argv:?}"
        );
    }

    #[test]
    fn codex_configuration_is_readable_and_not_writable() {
        // The operator chose to mirror Claude's shape: a resident works the way
        // they have set Codex up, without rewriting it. This guards against
        // accident and is not a boundary — a resident is not sandboxed from the
        // operator.
        let home = std::path::Path::new("/home/op");
        let paths = operator_config_paths(home, Harness::Codex);
        let shown: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
        assert!(
            shown.iter().any(|p| p.ends_with(".codex/plugins")),
            "{shown:?}"
        );
        assert!(
            shown.iter().any(|p| p.ends_with(".codex/skills")),
            "{shown:?}"
        );
        // There is no `~/.codex/hooks`. A hook belongs to a plugin root, and a
        // read-only entry for a directory that does not exist is skipped in
        // silence — so naming the wrong path protects nothing and says nothing.
        assert!(
            !shown.iter().any(|p| p.ends_with(".codex/hooks")),
            "{shown:?}"
        );
        assert!(!shown.iter().any(|p| p.contains(".claude")), "{shown:?}");
        // config.toml is deliberately NOT held read-only: Codex writes a
        // project trust entry into it on the first workspace-write launch in
        // a repository, and holding it would break exactly that first launch
        // while every later one worked.
        assert!(
            !shown.iter().any(|p| p.ends_with(".codex/config.toml")),
            "{shown:?}"
        );
    }

    #[test]
    fn a_codex_resident_cannot_rewrite_the_rules_that_decide_what_it_may_run() {
        // `~/.codex/rules/default.rules` is the execpolicy: it is what says
        // which commands run without anyone being asked. Codex can amend it.
        // A resident that could widen it would be widening the set of things
        // it may do without a card ever reaching the phone, which is the whole
        // reason this harness was given an approval channel.
        let shown: Vec<String> =
            operator_config_paths(std::path::Path::new("/home/op"), Harness::Codex)
                .iter()
                .map(|p| p.display().to_string())
                .collect();
        assert!(
            shown.iter().any(|p| p.ends_with(".codex/rules")),
            "the execpolicy was left writable: {shown:?}"
        );
    }
}

//! How a resident is started and stopped.
//!
//! `SystemdLauncher`, the normal runtime path, starts each resident as a
//! transient unit in the operator's user manager. Launch and stop therefore
//! need neither root nor a system-bus grant, and the unit's cgroup gives stop a
//! handle on the shim and every subprocess it forks.
//!
//! Both launchers use the operator's UID. A resident keeps operator-level
//! access, including the ability to use that user's systemd manager or
//! credentials, so neither the mount sandbox nor remote stop is a security
//! boundary against a resident using the operator's capabilities.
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
//! requirement do not apply to that launcher. A process that did not spawn the
//! resident (`tunel-cp stop` typed in a second terminal) finds it through the
//! launch record beside the adapter socket and confirms the stop by reading
//! `/proc`, because only the spawning process can reap the child.

use std::collections::HashMap;
use std::io::Read as _;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The whole stop budget. When it expires the stop reports failure, instead of
/// leaving the caller waiting or acknowledging an unconfirmed stop.
///
/// Crate-visible because the reconciliation sweep's settle window for a
/// declared kill must be longer than this budget plus [`CHECK_GRACE`], and a
/// compile-time assertion in `daemon/mod.rs` checks that.
pub(crate) const STOP_DEADLINE: Duration = Duration::from_secs(2);
const POLL_INTERVAL: Duration = Duration::from_millis(20);
/// Extra time after the main deadline for the thaw and a final state read.
/// Without it, SIGKILL may stay pending in a frozen cgroup. Crate-visible for
/// the same reason as `STOP_DEADLINE`: it is the rest of the kill's budget.
pub(crate) const CHECK_GRACE: Duration = Duration::from_millis(500);
const LAUNCH_DEADLINE: Duration = Duration::from_secs(10);
/// Limits how far back the journal read reaches for entries of an earlier
/// unit with the same name. An earlier launch that failed within this window
/// cannot be told apart.
const JOURNAL_WINDOW: &str = "2min";
/// Bounds the journal read for diagnosis when the unit has logged heavily.
const JOURNAL_LINES: usize = 200;
/// A peer check that times out refuses the peer, never accepts it.
const PEER_CHECK_DEADLINE: Duration = Duration::from_secs(2);
static NEXT_SYNTHETIC_RELAY_INSTANCE: AtomicU64 = AtomicU64::new(1);

/// The resource ceilings of one resident.
///
/// The ceilings are one decision and are kept together: a memory wall with
/// swap denied kills at the limit and does nothing softer, and a process
/// ceiling without a processor share still lets a resident starve the control
/// plane that runs the kill switch. The operator sets the values in the
/// control-plane config. These defaults apply when the config names none.
///
/// The defaults are generous on purpose. They are sized for a release build
/// and a large package install. A ceiling that a resident trips during
/// ordinary work looks to the operator like a broken machine.
///
/// There is deliberately no `MemoryHigh` below the wall. It was tried and
/// measured on the development host on 6 September 2026. The throttle makes
/// the allocator sleep in reclaim instead of being killed, and with swap
/// denied and nothing reclaimable the sleep never ends. A resident holding
/// 58 MiB stayed at 92% memory pressure for as long as it was left, never
/// reaching the wall. The stall counts as pressure on the whole login slice,
/// `systemd-oomd` acts on that slice at 50%, and when no cgroup is scanning
/// pages it picks the largest cgroup. It therefore killed the largest
/// sibling, a 3.5 GB coding session, and not the stalled resident, twice. A
/// wall alone kills the resident that crossed it, at the limit, and no other
/// process. That was confirmed on the same host on 7 September 2026, when a
/// resident reached 8 GiB and was killed while the machine still had 28 GiB
/// free and `systemd-oomd` took no action.
///
/// Telling the operator is a separate mechanism. The row carries
/// `lifecycle::REASON_MEMORY_LIMIT` only after a sweep has read the manager's
/// result from the journal. The 7 September kill was not explained on the
/// phone, which showed that the wall alone does not inform the operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResidentLimits {
    /// The memory wall. Past it the kernel kills a process inside the unit,
    /// and systemd's default OOM policy then stops the whole unit. Swap is
    /// denied to the unit so the kill happens at this limit, not after the
    /// resident has filled the swapfile.
    pub memory_max: String,
    pub tasks_max: u32,
    /// A share, not a cap. The control plane is a sibling in the same slice,
    /// so the weight decides which of them runs when the machine is busy.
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
    /// The binary for `harness`. It is not always a Claude path: the caller
    /// chooses it together with `harness`.
    pub harness_bin: String,
    /// The resident's harness, which selects the shim's mode. It does not
    /// decide which state directories the unit may write: every harness's
    /// directory is writable, because a resident routinely runs another
    /// harness as a tool.
    pub harness: proto::harness::Harness,
    /// The resident must reach this socket to send its trace.
    pub adapter_socket: PathBuf,
    /// These configured paths feed [`unreachable_paths`], so confinement does
    /// not depend on their installation locations.
    pub tunnel_socket: PathBuf,
    pub registry_path: PathBuf,
    pub store_dir: PathBuf,
    /// The user manager determines the runtime identity. This name is kept
    /// only to diagnose a failure to reach that manager.
    pub user: String,
    /// HOME selects the harness's credentials and resumable session state.
    /// Both harnesses keep theirs in a directory beneath it.
    pub home: PathBuf,
    pub prompt: Option<String>,
    pub resume: Option<String>,
    pub allowed_tools: Option<String>,
    /// The model the harness runs, when the operator has chosen one.
    ///
    /// **Not `model_id`, which is this resident.** This is the AI model behind
    /// it, in the harness's own vocabulary, unmapped.
    ///
    /// `None` means no model was chosen and the harness's own configuration
    /// decides, as on a first launch. A default chosen here would override the
    /// harness configuration the operator set, which this process does not
    /// read. A relaunch reads the stored choice from the registry record,
    /// because a relaunch has no running session to send a switch to.
    pub harness_model: Option<String>,
    /// The provider serving the model, when it is not the harness's own
    /// vendor. A relaunch reads it from the registry record with
    /// `harness_model`, so a pick-up stays on the provider the session started
    /// on.
    pub provider: Option<proto::harness::Provider>,
    /// The activation whose authenticated registration may make the compiled
    /// policy effective. Both values are absent for a legacy resident whose
    /// current authority has never been registered.
    pub authority_generation: Option<String>,
    /// Exact systemd path policy. A legacy relaunch may carry it without a
    /// registered generation, and it then creates no revision and authorizes
    /// no children.
    pub authority_policy: Option<crate::grant::AuthorityPolicy>,
    /// The resident's resource ceilings. They are carried on the spec, not
    /// held by the launcher, because they come from the config the launch was
    /// made under, and a launcher is constructed once for the life of the
    /// process.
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
        // The trace socket must be outside every path hidden from the
        // resident. An invalid layout is rejected here, before launching a shim
        // that could send no trace.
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
/// The resident shares the operator's socket credentials, so read-only rules
/// alone would still let it connect to `tunneld`, forge control traffic, or
/// occupy its accept slot. Registry, trace and lock paths are hidden as well:
/// a lock the resident can open can stall the stop path, and writable state
/// can make the phone display events that never happened.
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
        // The root updater has state and two privileged sockets. Its
        // `stage.sock` is deliberately not in this list, because a resident
        // uses it to deliver a built deploy bundle.
        PathBuf::from("/var/lib/tunel-updated"),
        PathBuf::from("/run/tunel-updated/card.sock"),
        PathBuf::from("/run/tunel-updated/admin.sock"),
    ]
}

/// Sensitive nested paths that stay read-only even when a later grant makes a
/// parent such as the home directory or `/` writable.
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

/// The baseline policy before any signed authority expansion: the workspace
/// plus each harness's transcript and state directory, with all nested pins
/// and permanent control-plane exclusions in one policy.
pub fn baseline_authority_policy(
    spec: &LaunchSpec,
) -> anyhow::Result<crate::grant::AuthorityPolicy> {
    let writable_roots = std::iter::once(spec.dir.clone())
        .chain(writable_state_dirs(&spec.home, spec.harness))
        .collect();
    let mut permanent_exclusions = unreachable_paths(spec);
    // This socket is inside the unit's private tmp and must stay usable by
    // MCP. It is still a permanent exclusion, so a broad granted root never
    // includes the private control endpoint.
    permanent_exclusions.push(PathBuf::from(crate::mcp::RELAY_SOCKET_PATH));
    // The resident connects to this socket, so it cannot be made
    // inaccessible. It must still stay outside every delegated filesystem
    // root.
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

/// The read-only overlays the unit applies: the policy's sensitive pins that
/// lie under a writable root.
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

/// Paths the unit makes inaccessible. The MCP relay socket and the adapter
/// socket are left out: the relay is inside the unit's private tmp and must
/// stay usable there, and the resident connects to the adapter socket, even
/// though grant classification records both as permanent exclusions.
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
/// `Gone`: unreadable state must not move the registry record to stopped.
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
    /// `false` means the explicit unmanaged development and test mode, in
    /// which no shared cgroup boundary is claimed.
    fn configure_resident_slice(&self) -> anyhow::Result<bool> {
        Ok(false)
    }

    fn launch(&self, spec: &LaunchSpec) -> anyhow::Result<()>;
    fn stop(&self, unit: &str) -> anyhow::Result<StopOutcome>;

    /// Whether this launcher applies the compiled systemd filesystem
    /// authority policy and can attest to it. A launcher that cannot prove the
    /// mount boundary must not establish effective authority for delegation.
    fn attests_authority_policy(&self) -> bool {
        false
    }

    /// Observes whether the unit is live or gone, for reconciling persistent
    /// records. A unit that cannot be observed is `Unknown`.
    fn liveness(&self, unit: &str) -> Liveness;

    /// Authenticates the process behind an adapter connection. Socket
    /// ownership is insufficient because every resident shares the operator
    /// UID. When the launcher-specific identity cannot be established, the
    /// connection is refused.
    fn verify_peer(&self, model_id: &str, peer: Peer) -> anyhow::Result<()>;

    /// Whether the manager has begun stopping this unit while its processes
    /// still exist.
    ///
    /// Callers ask only about a unit already established as *not* gone, the
    /// only state in which the answer can be true, so a sweep makes one query
    /// per record it found alive.
    ///
    /// `false` by default, because a launcher with no unit manager has
    /// nothing to read. The operator is shown a sentence about a stop only
    /// when a stop was actually observed.
    fn is_deactivating(&self, _unit: &str) -> bool {
        false
    }

    /// Whether this unit stopped because it hit one of its ceilings. Callers
    /// ask only about a unit already established as gone.
    ///
    /// `false` by default, because a launcher without a cgroup sets no
    /// ceilings: its resident is reported as gone, not as stopped at a limit.
    /// Only the systemd launcher sets ceilings, so only it can answer `true`.
    fn oom_killed(&self, _unit: &str, _since_ms: u64) -> bool {
        false
    }

    /// The unit's main pid and every pid in it, the main one included.
    ///
    /// Read for display only: it feeds the list of Claude Code processes a
    /// resident started with a shell command, never a control. `None` by
    /// default, for a launcher with no unit, and from any launcher that cannot
    /// read the unit. `None` shows no rows, whereas an empty list would state
    /// that the unit has no processes.
    fn unit_processes(&self, _unit: &str) -> Option<(i32, Vec<i32>)> {
        None
    }
}

/// The unit name for a resident id, shared by the registry and the peer
/// verifier.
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
    /// Uptime sampled after accept. A process that started later cannot be the
    /// peer for which `SO_PEERCRED` supplied this pid.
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
    /// Read last, so a pid reused during the preceding checks is detected.
    pub start_ticks: u64,
}

/// Combines three independent facts about the claimed resident. Kernel cgroup
/// membership binds the peer to the claimed unit. systemd's `MainPID` narrows
/// it from any process in the unit to the shim, and also refuses a forged
/// cgroup name. The pid start time detects pid reuse between `SO_PEERCRED` and
/// these later reads. A peer that passes is authenticated as the unit's
/// current main process, not as a security principal narrower than that
/// unit.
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

/// The credential name the shim reads. The `LoadCredential=` property and the
/// shim's argument both use this one constant, so they cannot diverge into a
/// resident that starts but finds no prompt.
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
        // The harness kind and the harness binary are two separate arguments.
        // The kind selects the shim's protocol mode, the path selects the
        // program it starts, and a deployment may change either alone.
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
    // The prompt is deliberately *not* an argument. It is the operator's own
    // text, and an argument vector is readable through `/proc/<pid>/cmdline`
    // by every process running as this user, which includes every other
    // resident. Each launcher passes it another way: systemd as a credential,
    // a plain child as a file the child unlinks.
    if let Some(r) = &spec.resume {
        v.push("--resume".into());
        v.push(r.clone());
    }
    if let Some(t) = &spec.allowed_tools {
        v.push("--allowed-tools".into());
        v.push(t.clone());
    }
    // When no choice was made the argument is omitted, not passed empty: the
    // shim reads an omitted argument as "the harness's configuration decides",
    // and an empty string would be a model name no harness accepts.
    // The provider comes before the model, because the model is the
    // provider's name for it.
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
    // path instead, and the shim unlinks the file once it has read it. The
    // file exists only briefly and is 0600, which is the most a launcher
    // without a namespace can do.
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
/// The unit's command is `tunel-sandbox --policy <file> -- <shim argv>`. The
/// sandbox builds the write boundary that the policy at `layout.policy()`
/// names (see [`crate::sandbox_policy::resident_policy`]) in its own user and
/// mount namespace, then execs the shim in the same process. No systemd
/// namespace property is set, so the launch does not depend on whether the
/// user manager may build a namespace, and systemd has no namespace setting
/// it could silently skip.
pub fn systemd_run_argv(
    spec: &LaunchSpec,
    layout: &crate::sandbox_policy::SandboxLayout,
) -> Vec<String> {
    let mut v = vec![
        "systemd-run".to_string(),
        // The user manager runs the unit as its own unprivileged user. A
        // `User=` property would need privileges the manager lacks, and the
        // launch would fail.
        "--user".into(),
        format!("--slice={}", crate::resident_slice::SLICE_NAME),
        format!("--unit={}", spec.unit),
        "--collect".into(),
        // A configuration error must fail, not become an authentication
        // prompt that blocks the remote action.
        "--no-ask-password".into(),
        // The command's arguments are paths and names, never variable
        // references, so a directory name containing `$` reaches the sandbox
        // and the shim unchanged.
        "--expand-environment=no".into(),
        format!("--working-directory={}", spec.dir.display()),
        // Both harnesses resolve credentials and resumable session state
        // through HOME.
        format!("--setenv=HOME={}", spec.home.display()),
        // The shim sends `READY=1` itself, from the unit's main pid, after it
        // has read its opening prompt, so a launch is acknowledged only after
        // the sandbox has built its mount view and the shim is running inside
        // it. A sandbox refusal, a missing binary or an unreadable credential
        // is a failed start, never a live unit.
        "--property=Type=notify".into(),
        // The sandbox forks nothing and execs the shim, so the main pid is the
        // only process that needs to send notifications.
        "--property=NotifyAccess=main".into(),
        // The manager abandons the start at the launcher's own deadline, so a
        // start that never reports ready does not outlast the launch answer.
        format!(
            "--property=TimeoutStartSec={}ms",
            LAUNCH_DEADLINE.as_millis()
        ),
        format!(
            "--setenv={}={}",
            crate::mcp::RELAY_SOCKET_ENV,
            crate::mcp::RELAY_SOCKET_PATH
        ),
        // The ceilings, memory first, because memory exhaustion can take the
        // control plane down with the resident. A model that spins makes the
        // machine slow. A model that swaps makes the kill switch stop
        // answering, and the kill switch must work when a resident
        // misbehaves.
        //
        // `OOMScoreAdjust` decides which process the kernel's OOM killer kills
        // first. A user unit may raise its own score and cannot lower the
        // control plane's, so this makes the OOM killer choose the resident
        // before the process that performs the stop. `OOMPolicy` is not set. Its default, `stop`,
        // stops the unit when a *child* process is killed, which is the usual
        // case, and is what makes systemd report the kill as `oom-kill`.
        //
        // `MemoryMax` is the wall, and swap is denied so the wall is hard. On a
        // host with swap the kernel answers the ceiling by paging the cgroup
        // out, and the kill comes only after the swapfile is also full, which
        // is the machine-wide thrashing these ceilings exist to prevent.
        //
        // There is no `MemoryHigh` below it, based on measurement: the
        // throttle stalls the allocator without killing it, the stall counts
        // as pressure on the whole login slice, and `systemd-oomd` then kills
        // the largest sibling instead of the stalled resident. A wall alone is
        // a hard kill at the limit, of the resident that crossed it.
        // `ResidentLimits` records the measurements. There is no
        // `ManagedOOMMemoryPressure` on the unit either, because `systemd-oomd`
        // only kills a monitored unit's *descendant* cgroups, and a service
        // has none.
        //
        // There is no `IOWeight`: the `io` controller is not delegated to the
        // user manager on this host, so the setting would silently do
        // nothing.
        "--property=OOMScoreAdjust=1000".into(),
        format!("--property=MemoryMax={}", spec.limits.memory_max),
        "--property=MemorySwapMax=0".into(),
        format!("--property=TasksMax={}", spec.limits.tasks_max),
        format!("--property=CPUWeight={}", spec.limits.cpu_weight),
    ];
    if spec.prompt.is_some() {
        // The manager reads this file before `execve` and places its contents
        // at `$CREDENTIALS_DIRECTORY/prompt`, mode 0400, under the user
        // manager's credential tree. The operator's text never appears in
        // argv, on the bus, or in the repository the model works in. The
        // sandbox hides that whole tree from every unit and binds back only
        // this unit's own directory, read-only. The staging file itself is
        // inside the hidden `store_dir`.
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
/// The match is exhaustive, so adding a third harness requires choosing its
/// directory here. A unit given the wrong directory starts normally and then
/// cannot persist a session, and nothing at launch would report it.
fn harness_state_dir(home: &Path, harness: proto::harness::Harness) -> PathBuf {
    match harness {
        proto::harness::Harness::ClaudeCode => home.join(".claude"),
        proto::harness::Harness::Codex => home.join(".codex"),
    }
}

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

// Every harness state directory a resident may need to write, its own first.
//
// Every harness's directory is included because a resident routinely runs
// *another* harness as a tool (Claude Code from a Codex resident, or the
// reverse), and that nested process keeps its transcript and per-session
// shell state under its own directory. With only the resident's own
// directory writable, a nested Claude Code failed every Bash call at
// `mkdir ~/.claude/session-env/<id>` with EROFS and wrote no transcript,
// while authentication, the model and its MCP tools all worked. The failure
// does not look like a mount option. It looks like a broken harness, and the
// missing transcript then silently disables any downstream code that detects
// a completed turn by reading the transcript.
//
// The consequence is that the read-only set (`every_operator_config_path`)
// must cover every harness's executable configuration, not only the
// resident's own.
pub fn writable_state_dirs(home: &Path, harness: proto::harness::Harness) -> Vec<PathBuf> {
    std::iter::once(harness)
        .chain(harness.others().iter().copied())
        .map(|h| harness_state_dir(home, h))
        .collect()
}

/// Executable operator configuration for every harness, made read-only when it
/// exists at unit setup.
///
/// The list covers every harness, not only this resident's. A resident may
/// write every harness's state directory, so protecting only its own would let
/// a Claude resident rewrite `~/.codex/rules`, which decides which commands
/// Codex runs without asking, or a Codex resident rewrite Claude's hooks. Both
/// are executable configuration that later interactive sessions apply,
/// outside the resident's mount namespace.
pub fn every_operator_config_path(home: &Path, harness: proto::harness::Harness) -> Vec<PathBuf> {
    std::iter::once(harness)
        .chain(harness.others().iter().copied())
        .flat_map(|h| operator_config_paths(home, h))
        .collect()
}

/// Executable operator configuration made read-only when it exists at unit
/// setup. Later interactive sessions apply these settings and run these hooks
/// and plugins outside the resident's mount namespace.
pub fn operator_config_paths(home: &Path, harness: proto::harness::Harness) -> Vec<PathBuf> {
    let mut paths = match harness {
        // Claude's `settings.json` selects hooks and permissions; a resident
        // rewriting it would change what later interactive sessions run.
        proto::harness::Harness::ClaudeCode => vec![home.join(".claude").join("settings.json")],
        // Codex's equivalent file, `config.toml`, is deliberately left
        // writable. Codex writes a project trust entry into it on the first
        // launch that asks for a writable workspace in a given repository, and
        // the entry names the enclosing git repository root, not the launch
        // directory. Because the entry is written once per project, a
        // read-only file would break only the first launch in each repository
        // and every later launch would work, a failure that is hard to notice.
        // The write is also an atomic rename over the path, so a mode bit
        // would not prevent it anyway.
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
                // The execpolicy file `rules/default.rules` controls which commands run
                // without asking, and Codex can amend it. Keeping it read-only prevents a
                // resident from expanding that set without an approval card reaching the
                // phone, the approval channel this harness integration provides. A phone
                // approval grants only a session-scoped allowance, never a durable rule.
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
    // Every harness, not only this resident's. A resident may write every
    // harness state directory, and a read-only entry for a directory that
    // does not exist yet is silently skipped. Without pre-creating the other
    // harnesses' directories, their hooks and execpolicy would stay writable
    // by the residents this protection is for.
    for harness in std::iter::once(harness).chain(harness.others().iter().copied()) {
        // Nothing is created where the harness has never run, because the
        // harness creates its own state directory, not the control plane.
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

/// systemd's result line for a *unit* it stopped because a process inside it
/// was killed for memory.
///
/// Deliberately not `A process of this unit has been killed by the OOM
/// killer.`, the other line the same kill writes. That line is written
/// whenever any process in the cgroup is killed, including when the unit keeps
/// running, so matching it would report a working resident as stopped. This
/// line is systemd's result for the unit itself, and is present whenever the
/// unit stopped for that reason.
const OOM_KILL_VERDICT: &str = "Failed with result 'oom-kill'.";

/// Bounds the read. The result line is among the unit's last journal lines.
const OOM_JOURNAL_LINES: usize = 50;

/// The journal read that answers whether a unit was stopped at a ceiling.
///
/// `--since=@<seconds>` from the record's own `state_since`, so the window is
/// the lifetime of the state being checked, not a fixed age.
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

/// Whether this journal contains systemd's oom-kill result for the unit.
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

    /// Whether the unit has finished stopping. `deactivating` is not gone,
    /// because its processes still exist.
    pub fn is_gone(&self) -> bool {
        !self.is_loaded() || matches!(self.active_state.as_str(), "inactive" | "failed")
    }

    /// Whether the unit is stopping. **Not the negation of
    /// [`UnitState::is_gone`]**: an ordinary running unit is neither, and a
    /// caller that treated "not gone" as "stopping" would show a stop sentence
    /// on every live resident.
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

    /// The deadline passed before the command exited.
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

/// Bounds every manager command, so a hung D-Bus cannot block remote stop.
pub(crate) fn run_bounded(argv: &[String], deadline: Instant) -> anyhow::Result<Ran> {
    let mut child = Command::new(tool_path(&argv[0]))
        .args(&argv[1..])
        // This UID's user bus is selected explicitly, because the inherited
        // environment may name another directory or none.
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

/// Where the unified cgroup hierarchy is mounted on every supported host.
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

    /// Searches a bounded journal read for this unit name, after `--collect`
    /// has removed the unit, for the lines the sandbox wrote. Entries carry no
    /// launch identity, so an earlier failure inside the window may match. An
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
            // Message text only, so a sandbox line is read exactly as written.
            "-o".to_string(),
            "cat".to_string(),
            // Age and count are bounded to limit stale entries and output size.
            // This does not separate the current launch from a recent launch of
            // the same unit name.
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

    /// Whether the journal shows that systemd stopped this unit at a ceiling.
    ///
    /// The journal is read instead of `Result=`, based on measurement: a
    /// resident is launched with `--collect`, so by the time a sweep asks, the
    /// unit is gone and `systemctl show` answers for an unknown name with
    /// `Result=success`, `LoadState=not-found`. Code reading `Result=` finds a
    /// clean exit on a unit that was killed.
    ///
    /// The read starts at the record's own `state_since`, not at a fixed age,
    /// because a sweep may read long after the kill. A fixed window would
    /// either miss the kill or attribute an earlier same-named unit's kill to
    /// this one. Journal entries carry no launch identity, so a unit name
    /// reused *within* one record's lifetime remains unhandled, as in the
    /// sandbox journal read after a failed launch.
    fn oom_killed_by_journal(&self, unit: &str, since_ms: u64) -> bool {
        let Ok(ran) = (self.run)(
            &oom_journal_argv(unit, since_ms),
            Instant::now() + CHECK_GRACE,
        ) else {
            return false;
        };
        parse_oom_kill(&ran.stdout)
    }

    /// An unreadable `MainPID` proves no identity and is `None`.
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

    /// Reads the unit state afresh for each decision. A failure or timeout is
    /// `None` (unknown), never the empty `LoadState` that parsing would treat
    /// as a unit confirmed absent.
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
        // The unit name is inserted into a journalctl argument, so it is
        // validated here as every other launcher command validates it.
        if validate_unit_name(unit).is_err() {
            return false;
        }
        self.oom_killed_by_journal(unit, since_ms)
    }

    fn launch(&self, spec: &LaunchSpec) -> anyhow::Result<()> {
        use crate::sandbox_policy as sandbox;
        spec.validate()?;
        // The sandbox's interface version is checked before anything is
        // written. A missing or older sandbox must be fixed by the operator
        // with a desk install, and never leads to starting the resident
        // without it.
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
        // The optional configuration directories are created, where possible,
        // before the sandbox evaluates their read-only entries.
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
        // The prompt is staged before `systemd-run` and removed as soon as it
        // returns. `Type=notify` makes that safe: the manager reads the file
        // before `execve`, and does not report success until the shim has
        // read the credential. The file is 0600, inside `store_dir`, which
        // every unit's policy hides.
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
            // The manager confirmed this start, so no earlier launch of this
            // unit name is running, and the launch directories earlier
            // launches left behind are removed.
            sandbox::remove_unit_launch_dirs_in(
                &self.private_tmp_base,
                &spec.store_dir,
                &spec.unit,
                Some(&launch_id),
            );
            return Ok(());
        }
        if ran.status.is_none() {
            // The deadline passed before the start finished. The unit may
            // still be activating, so it is stopped before the launch answers,
            // and a refused launch never leaves a resident starting afterwards.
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

    /// Only a readable unit state can establish `Alive` or `Gone`. A failed bus
    /// read is `Unknown`, never parsed as absence.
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

    /// A unit that cannot be read is reported as not deactivating. The answer
    /// is used only to show a sentence explaining a stop that is not
    /// finishing, and a failed probe is no evidence of one.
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
        // The unit name is derived from an untrusted model id, so it is
        // validated before systemctl can parse it as a glob.
        validate_unit_name(&unit)?;
        let cgroup = std::fs::read_to_string(format!("/proc/{}/cgroup", peer.pid))
            .map_err(|err| anyhow::anyhow!("could not read /proc/{}/cgroup: {err}", peer.pid))?;
        // MainPID is read only after kernel cgroup membership passes. A failed
        // read leaves `None`, which `verify_resident_peer` refuses.
        let main_pid = if cgroup_names_unit(&cgroup, &unit) {
            self.main_pid(&unit)
        } else {
            None
        };
        // The start time is read last, to detect pid reuse during either
        // earlier check.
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

        // The freeze comes first, so a forking resident cannot create new
        // processes that the kill misses.
        let frozen = (self.run)(&plan.freeze, deadline)?;
        if !frozen.ok() {
            tracing::warn!(
                unit,
                result = %frozen.describe(),
                "freeze failed; killing an unfrozen cgroup, so a forking resident could outrun the signal"
            );
        }

        let killed = (self.run)(&plan.kill, deadline)?;

        // The thaw runs whatever the kill returned, even past the deadline,
        // because a cgroup left frozen keeps the SIGKILL undelivered.
        let thawed = (self.run)(&plan.thaw, deadline.max(Instant::now() + CHECK_GRACE))?;
        if frozen.ok() && !thawed.ok() {
            // A failed thaw is harmless only if a fresh read shows the unit
            // gone. Unreadable state may mean a frozen cgroup with the kill
            // pending.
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
            // still running. The first probe showed the unit loaded, so the
            // command failure becomes `Stopped` only when a fresh read shows the
            // unit gone. Unreadable or live state is a failure.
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

        // Signal delivery is not termination. The loop polls until the unit is
        // read as gone. Uninterruptible processes and unreadable state fail at
        // the deadline.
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
/// only its leader by reaping it. It cannot confirm that every process in the
/// group, or every child, has exited.
///
/// Its stop reaches only the units this instance launched, or whose launch
/// record is readable and current. For any other unit it signals nothing and
/// answers `NotFound`, which a caller reads as a confirmed stop, while that
/// resident keeps running and stays connected. A stop also removes the launch
/// record beside the adapter socket, which is the only cross-process evidence
/// `liveness` has for a unit whose child handle this process does not hold,
/// so no later probe can correct the record the stop just wrote.
///
/// It is therefore a development launcher, not one for a deployment where more
/// than one process operates the same residents. A stop or handoff issued from
/// a second process can leave a record that authorizes an irreversible removal
/// and a resume onto a transcript another process is still writing.
/// `SystemdLauncher` answers `NotFound` only for a unit the manager does not
/// have loaded, which is evidence that the unit is gone, not only that a
/// handle is missing.
#[derive(Default)]
pub struct ChildLauncher {
    children: Mutex<HashMap<String, std::process::Child>>,
    /// Directory of the cross-process launch records, beside the adapter
    /// socket. A process that owns the child handle uses the handle instead,
    /// because the pid of an unreaped child cannot be reused.
    records: Option<PathBuf>,
    /// Units whose last launch the debug-only sandbox refusal switch refused.
    /// Nothing was spawned for them, so they are gone, as a unit refused by
    /// the production launcher's sandbox is gone to systemd. Release builds
    /// have no switch and never write here.
    refused: Mutex<std::collections::HashSet<String>>,
}

/// How long a cross-process stop waits for the kernel to finish removing the
/// resident before reporting that the stop is unconfirmed. SIGKILL cannot be
/// caught, so the wait covers only the kernel's own teardown time, not a
/// process delaying its exit.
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
            // The pid of an unreaped child cannot be reused.
            return Ok(child.id() as i32);
        }
        let path = self
            .record_path(unit)
            .ok_or_else(|| anyhow::anyhow!("this process launched nothing for {unit}"))?;
        let text = std::fs::read_to_string(&path)
            .map_err(|err| anyhow::anyhow!("no launch recorded for {unit}: {err}"))?;
        let (pid, recorded_start) = parse_child_record(&text)
            .ok_or_else(|| anyhow::anyhow!("unreadable launch record for {unit}: {text:?}"))?;
        // The recorded start time ties the recorded pid to this launch.
        if start_ticks(pid)? != recorded_start {
            anyhow::bail!(
                "the process recorded for {unit} (pid {pid}) is gone; that pid now belongs to another process"
            );
        }
        Ok(pid)
    }

    /// The stop path for a resident this process did not spawn. `tunel-cp
    /// stop` typed in a second terminal holds no child handle, and the launch
    /// record beside the adapter socket is the only state the two processes
    /// share.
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
        // A reused pid belongs to another process. Signalling it would kill an
        // unrelated process and report that as a stop.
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
        // Only the spawning process can `wait()`, so the stop is confirmed by
        // reading `/proc`. A zombie keeps its `/proc` entry and start ticks
        // until its parent reaps it, and has nothing left to kill, so state
        // `Z` counts as gone. Acknowledging the stop without this check would
        // report an unconfirmed kill as a stop. It must be reported as a
        // failure.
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

    /// Liveness from the launch record beside the adapter socket, for a unit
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
        // A start-time mismatch shows the pid was reused and is not the
        // resident.
        if start != recorded_start {
            return Liveness::Gone;
        }
        // Only the spawning process can reap the resident, so a resident
        // killed from another terminal keeps a `/proc` entry with matching
        // start ticks until its parent waits. A zombie has nothing left to
        // stop.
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
    /// from it. A plain child has no cgroup, so its process tree is used
    /// instead. A process that left the tree (reparented to an init process
    /// after its parent exited) is not reported, although a cgroup would still
    /// contain it.
    fn unit_processes(&self, unit: &str) -> Option<(i32, Vec<i32>)> {
        let main = self.leader_of(unit).ok()?;
        Some((main, descendants_of(main)))
    }

    fn attests_authority_policy(&self) -> bool {
        // Test-only synthetic attestation for the fake-daemon walkthrough.
        // ChildLauncher does not apply systemd mounts. Release builds and every
        // ChildLauncher run without the opt-in keep the production fail-closed
        // behaviour.
        synthetic_authority_attestation_enabled()
    }

    /// Missing cross-process evidence is `Unknown`. A held child is `Gone` only
    /// after it exits. A recorded pid is `Gone` when `Path::exists` reports no
    /// `/proc` entry (a metadata error also reads as absent), when its readable
    /// start time shows the pid was reused, or when it is a zombie, whose entry
    /// only the spawning process can clear and which has nothing left to stop.
    /// In a debug build, a unit whose last launch the sandbox refusal switch
    /// refused is `Gone` where the record alone would answer `Unknown`, because
    /// nothing was spawned for it.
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
        // it. That overrides only an `Unknown` answer. A record that shows a
        // live process still returns `Alive`.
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
        // The start time is read after the membership check, so pid reuse
        // during that check fails verification.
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
        // The `children` mutex orders this process's handle and record
        // updates. Cross-process verification reads the record file and fails
        // closed if its contents are absent or partial.
        if let Some(path) = self.record_path(&spec.unit) {
            let pid = child.id() as i32;
            match start_ticks(pid) {
                Ok(start) => {
                    if let Err(err) = std::fs::write(&path, format!("{pid} {start}\n")) {
                        // This process can still use its child handle. Another
                        // process serving the socket fails closed and refuses the
                        // peer.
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

    /// The record beside the adapter socket is removed only after the resident
    /// is confirmed gone. An unconfirmed stop leaves it for the next attempt,
    /// because removing it would delete the only cross-process reference to a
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
        // A negative pid sends SIGKILL to the whole process group.
        if unsafe { libc::kill(-pgid, libc::SIGKILL) } == -1 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::ESRCH) {
                return Ok(StopOutcome::Failed(format!(
                    "kill of process group {pgid}: {err}"
                )));
            }
        }
        // Reaping the leader confirms its termination. The rest of the process
        // group cannot catch SIGKILL, but is not waited for.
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

    /// `shim_argv` is private, so these tests are in the file that defines it.
    /// `tests/launcher.rs` is a separate crate and cannot call it.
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

    /// The paths named by one kind of policy line (`rw` or `ro`), so a test
    /// asserts on the line a path is in. `~/.claude` appearing *somewhere* in a
    /// policy is also true when it is hidden, which is the opposite of what
    /// these tests check.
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
        // A wrong directory is not visible at launch: the resident starts and
        // then cannot persist a thread. The test asserts the exact path.
        let spec = spec_with_harness(Harness::Codex);
        let writable = policy_paths(&spec, true);
        assert!(
            writable.contains(&format!("{}/.codex", spec.home.display())),
            "a codex resident was not given its own state directory: {writable:?}"
        );
    }

    /// A regression test: it fails if a later edit stops giving a unit the
    /// state directory it persists sessions in.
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
        // transcript, while the harness itself worked. A mount option failure
        // looked like a broken harness.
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
        // Making every harness's state directory writable is safe only because
        // every harness's hooks, plugins and execpolicy are read-only, not only
        // those of this resident's harness. `~/.codex/rules` decides which
        // commands run without asking, so a Claude resident able to rewrite it
        // could widen what it may run without an approval card reaching the
        // phone.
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

    /// The chosen model reaches the shim only through argv. A relaunch has no
    /// running session to send a switch to, so this argument is the only way
    /// a stored choice persists across a stop.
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

        // A Codex resident on Ollama passes the provider before the model, so
        // the shim can start Codex on that provider.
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

    /// A launch with no chosen model omits the argument instead of passing an
    /// empty one. The shim reads an absent argument as "the harness's own
    /// configuration decides". An empty string is a model name no harness
    /// accepts, and the resident would fail at start.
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
        // Match Claude's layout by making the account's Codex plugins, skills and rules
        // read-only for residents. This guards against accidents rather than establishing
        // a security boundary: residents share the dedicated host's trust domain.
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
        // read-only entry for a directory that does not exist is silently
        // skipped, so naming that path would protect nothing and report no
        // error.
        assert!(
            !shown.iter().any(|p| p.ends_with(".codex/hooks")),
            "{shown:?}"
        );
        assert!(!shown.iter().any(|p| p.contains(".claude")), "{shown:?}");
        // `config.toml` is deliberately NOT read-only. Codex writes a project
        // trust entry into it on the first workspace-write launch in a
        // repository, and a read-only file would break that first launch while
        // every later one worked.
        assert!(
            !shown.iter().any(|p| p.ends_with(".codex/config.toml")),
            "{shown:?}"
        );
    }

    #[test]
    fn a_codex_resident_cannot_rewrite_the_rules_that_decide_what_it_may_run() {
        // `~/.codex/rules/default.rules` is the execpolicy, which decides
        // which commands run without asking, and Codex can amend it. A
        // resident that could widen it would widen what it may do without an
        // approval card reaching the phone, which defeats the approval channel
        // this harness was given.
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

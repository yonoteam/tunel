//! Starting and stopping an app: a confined transient user unit, or a child
//! process where there is no user manager (`--no-systemd`, and tests).
//!
//! An app is stopped the way a service is, not the way a resident is: SIGTERM,
//! then [`APP_STOP_GRACE`] to save, then SIGKILL. A resident is frozen and
//! killed at once because a wedged harness must not delay the kill switch. An
//! app holds the operator's data and is told to save first.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::manifest::{AppKind, AppSpec};
use crate::launcher::{
    parse_proc_state, parse_start_ticks, parse_unit_state, run_bounded, Ran, ResidentLimits,
};
use crate::lockfile;
use crate::sandbox_policy::{self as sandbox, SandboxLayout};

/// How long an app has to save and exit after SIGTERM before it is killed.
pub const APP_STOP_GRACE: Duration = Duration::from_secs(10);

/// The time `systemd-run` has to report the unit started. The report comes
/// after the sandbox has built its view and the app's `execve` has succeeded.
pub const START_DEADLINE: Duration = Duration::from_secs(10);
/// The deadline for a user-manager query other than a stop.
pub const QUERY_DEADLINE: Duration = Duration::from_secs(5);
/// The time a stop may take beyond the `TimeoutStopSec` grace systemd applies.
pub const STOP_MARGIN: Duration = Duration::from_secs(5);
/// The deadline for the sandbox's interface version check.
pub const INTERFACE_DEADLINE: Duration = Duration::from_secs(2);
/// The time a process group has to exit after SIGKILL.
const KILL_DEADLINE: Duration = Duration::from_secs(2);
const POLL_INTERVAL: Duration = Duration::from_millis(20);
/// How far back, and how many lines, of a failed unit's journal are read for
/// the sandbox's error. `--collect` removes the unit, so the journal is the
/// only remaining record of why it did not start.
const JOURNAL_WINDOW: &str = "2min";
const JOURNAL_LINES: usize = 200;

const UNIT_PREFIX: &str = "tunel-app-";
const UNIT_SUFFIX: &str = ".service";

#[derive(Debug, Clone)]
pub struct AppLaunch {
    pub unit: String,
    pub spec: AppSpec,
    pub loopback_port: u16,
    pub app_origin: String,
    /// The binary that serves a static app, as `tunel-cp serve-static`.
    pub tunel_cp_bin: PathBuf,
    /// Made inaccessible inside the unit. Includes the adapter socket itself:
    /// an app, unlike a resident, has no trace to send.
    pub control_paths: Vec<PathBuf>,
    pub limits: ResidentLimits,
    pub home: PathBuf,
    /// The public port was held by another folder before this one, so the
    /// origin's storage may hold that folder's data.
    pub reassigned: bool,
    /// `tunel-cp`'s store, which holds this launch's own directory (its
    /// policy and its tmp) and which every unit hides.
    pub store_dir: PathBuf,
    /// The `tunel-sandbox` binary the unit is started through.
    /// [`crate::sandbox_policy::DEFAULT_SANDBOX_BIN`] in production.
    pub sandbox_bin: PathBuf,
}

pub fn unit_for_port(public: u16) -> String {
    format!("{UNIT_PREFIX}{public}{UNIT_SUFFIX}")
}

/// Whether `name` is exactly an app unit's name, so no glob or other unit can
/// be handed to systemctl as one.
pub fn is_app_unit(name: &str) -> bool {
    name.strip_prefix(UNIT_PREFIX)
        .and_then(|s| s.strip_suffix(UNIT_SUFFIX))
        .and_then(|port| port.parse::<u16>().ok().map(|p| unit_for_port(p) == name))
        .unwrap_or(false)
}

/// Resolves an app's program path. An absolute path is used as written,
/// because a system program such as `/usr/bin/python3` may run and the unit's
/// confinement limits what it may write. A name with no `/` is left to
/// `PATH`. A relative path with a `/` is resolved against the app folder,
/// canonicalised, and must stay inside it, so `./run.sh` means the folder's
/// script under either launcher.
pub fn resolve_program(folder: &Path, program: &str) -> anyhow::Result<PathBuf> {
    if program.starts_with('/') || !program.contains('/') {
        return Ok(PathBuf::from(program));
    }
    let folder = folder.canonicalize().map_err(|e| {
        anyhow::anyhow!(
            "the app folder {} could not be resolved: {e}",
            folder.display()
        )
    })?;
    let resolved = folder.join(program).canonicalize().map_err(|e| {
        anyhow::anyhow!("the program {program} could not be found in the app folder: {e}")
    })?;
    if !resolved.starts_with(&folder) {
        anyhow::bail!("the program {program} leads outside the app folder");
    }
    Ok(resolved)
}

/// The process an app runs: its own command, with the program resolved by
/// [`resolve_program`], or the static server.
pub fn app_command(l: &AppLaunch) -> anyhow::Result<Vec<String>> {
    Ok(match &l.spec.kind {
        AppKind::Serve { command, .. } => {
            let Some((program, args)) = command.split_first() else {
                anyhow::bail!("{} has no command", l.unit);
            };
            std::iter::once(
                resolve_program(&l.spec.folder, program)?
                    .display()
                    .to_string(),
            )
            .chain(args.iter().cloned())
            .collect()
        }
        AppKind::Static { entry } => {
            let mut argv = vec![
                l.tunel_cp_bin.display().to_string(),
                "serve-static".into(),
                "--root".into(),
                l.spec.folder.display().to_string(),
                "--entry".into(),
                entry.clone(),
                "--port".into(),
                l.loopback_port.to_string(),
            ];
            if l.reassigned {
                argv.push("--clear-site-data".into());
            }
            argv
        }
    })
}

/// The environment both launchers give an app.
fn app_env(l: &AppLaunch) -> [(&'static str, String); 3] {
    [
        ("HOME", l.home.display().to_string()),
        ("PORT", l.loopback_port.to_string()),
        ("TUNEL_APP_ORIGIN", l.app_origin.clone()),
    ]
}

/// The `systemd-run` command line that starts an app as a confined unit.
///
/// The unit's command is `tunel-sandbox --policy <file> -- <app command>`.
/// The sandbox builds the write boundary named by the policy at
/// `layout.policy()` (see [`crate::sandbox_policy::app_policy`]), a narrowed
/// form of a resident's, then executes the app command. No systemd namespace
/// property is set, so a user manager unable to build a namespace has no
/// property to skip silently. The ceilings and the stop behaviour remain
/// systemd properties.
///
/// The command's arguments are passed as written: neither launcher expands
/// variables in them, so an app reads `PORT` from its environment.
pub fn app_run_argv(l: &AppLaunch, layout: &SandboxLayout) -> anyhow::Result<Vec<String>> {
    let mut v = vec![
        "systemd-run".to_string(),
        "--user".into(),
        format!("--slice={}", crate::resident_slice::SLICE_NAME),
        format!("--unit={}", l.unit),
        "--collect".into(),
        "--no-ask-password".into(),
        "--expand-environment=no".into(),
        format!("--working-directory={}", l.spec.folder.display()),
    ];
    for (key, value) in app_env(l) {
        v.push(format!("--setenv={key}={value}"));
    }
    v.extend([
        // The start completes when the sandbox's helper sends `READY=1`, which
        // it does only after the app's `execve` succeeds. A refused view or a
        // missing program is then a failed start rather than a unit that exits
        // a moment later.
        "--property=Type=notify".to_string(),
        // The helper is a process the sandbox forks, not the main process, so
        // `all` is required. Its message sets `NOTIFYACCESS=none`, after which
        // the app cannot send notifications to the manager.
        "--property=NotifyAccess=all".into(),
        // The manager abandons the start at the launcher's deadline, so a start
        // that never reports ready cannot continue after the open is answered.
        format!(
            "--property=TimeoutStartSec={}ms",
            START_DEADLINE.as_millis()
        ),
        "--property=OOMScoreAdjust=1000".into(),
        format!("--property=MemoryMax={}", l.limits.memory_max),
        "--property=MemorySwapMax=0".into(),
        format!("--property=TasksMax={}", l.limits.tasks_max),
        format!("--property=CPUWeight={}", l.limits.cpu_weight),
        "--property=KillSignal=SIGTERM".into(),
        format!("--property=TimeoutStopSec={}", APP_STOP_GRACE.as_secs()),
    ]);
    let command = app_command(l)?;
    v.push(l.sandbox_bin.display().to_string());
    v.push("--policy".into());
    v.push(layout.policy().display().to_string());
    v.push("--".into());
    v.extend(command);
    Ok(v)
}

pub trait AppLauncher: Send + Sync {
    fn private_tmp_base(&self) -> &Path {
        Path::new("/tmp")
    }
    /// Unlike `running_units`, reports a failed manager listing as an error, so
    /// startup admission does not read it as no running apps.
    fn units_for_rollout(&self) -> anyhow::Result<Vec<String>> {
        Ok(self.running_units())
    }
    fn start(&self, l: &AppLaunch) -> anyhow::Result<()>;
    /// Stops the app, giving it [`APP_STOP_GRACE`] to save. Stopping an app
    /// that is not running succeeds.
    fn stop(&self, unit: &str) -> anyhow::Result<()>;
    fn is_running(&self, unit: &str) -> bool;
    fn running_units(&self) -> Vec<String>;
}

// ------------------------------------------------------------------ systemd

use crate::launcher::CommandRunner;

/// Apps as transient units in the operator's user manager.
pub struct SystemdAppLauncher {
    run: CommandRunner,
    private_tmp_reader: Box<dyn Fn() -> anyhow::Result<String> + Send + Sync>,
    private_tmp_base: PathBuf,
}

impl Default for SystemdAppLauncher {
    fn default() -> Self {
        Self {
            run: Box::new(run_bounded),
            private_tmp_reader: Box::new(crate::sandbox_policy::read_host_private_tmp_config),
            private_tmp_base: PathBuf::from("/tmp"),
        }
    }
}

impl SystemdAppLauncher {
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

    fn systemctl(&self, rest: &[&str], within: Duration) -> anyhow::Result<Ran> {
        let mut argv = vec!["systemctl".to_string(), "--user".to_string()];
        argv.extend(rest.iter().map(|s| (*s).to_string()));
        (self.run)(&argv, Instant::now() + within)
    }

    /// The sandbox's journal line for a failed start, if any. Journal entries
    /// carry no launch identity, so an earlier failure of the same unit inside
    /// the window may be returned. An unreadable journal yields `None`.
    fn sandbox_journal(&self, unit: &str) -> Option<sandbox::SandboxJournal> {
        let argv: Vec<String> = [
            "journalctl",
            "--user",
            "--no-pager",
            // Message text only, so the sandbox's line is read without journal
            // metadata.
            "-o",
            "cat",
            &format!("--since=-{JOURNAL_WINDOW}"),
            &format!("--lines={JOURNAL_LINES}"),
            "-u",
            unit,
        ]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
        sandbox::read_failed_journal(Instant::now() + QUERY_DEADLINE, |bound| {
            (self.run)(&argv, bound).ok().map(|ran| ran.stdout)
        })
    }

    /// `None` when the state could not be read.
    fn gone(&self, unit: &str) -> Option<bool> {
        let ran = self
            .systemctl(
                &[
                    "show",
                    unit,
                    "--property=LoadState,ActiveState,SubState",
                    "--no-pager",
                    "--no-ask-password",
                ],
                QUERY_DEADLINE,
            )
            .ok()?;
        ran.ok().then(|| parse_unit_state(&ran.stdout).is_gone())
    }
}

impl AppLauncher for SystemdAppLauncher {
    fn private_tmp_base(&self) -> &Path {
        &self.private_tmp_base
    }
    /// Checks the sandbox's interface version, prepares this launch's
    /// directory, and starts the unit. A start that fails or times out removes
    /// that directory once no process can be running in it. A confirmed start
    /// removes the directories earlier launches of the same unit left.
    fn start(&self, l: &AppLaunch) -> anyhow::Result<()> {
        if !is_app_unit(&l.unit) {
            anyhow::bail!("{:?} is not an app unit name", l.unit);
        }
        // Checked before anything is written. A missing or older sandbox is
        // fixed by a desk install, and the app is never started without it.
        sandbox::check_interface(&l.sandbox_bin, |argv| {
            (self.run)(argv, Instant::now() + INTERFACE_DEADLINE)
        })
        .map_err(anyhow::Error::new)?;
        sandbox::check_private_tmp_protection(|| (self.private_tmp_reader)())
            .map_err(anyhow::Error::new)?;
        let private_root = sandbox::private_root_in(
            &self.private_tmp_base,
            unsafe { libc::geteuid() },
            &l.store_dir,
        )?;
        let launch_id = sandbox::new_launch_id();
        let layout = SandboxLayout::new(
            &private_root,
            &l.unit,
            &launch_id,
            &crate::launcher::runtime_dir(),
        )?;
        let argv = app_run_argv(l, &layout)?;
        if let Err(err) = sandbox::prepare_launch_dir(&layout, &sandbox::app_policy(l, &layout)) {
            sandbox::remove_launch_dir_in(
                &self.private_tmp_base,
                &l.store_dir,
                &l.unit,
                &launch_id,
            );
            return Err(err.context(format!("{} was not started", l.unit)));
        }
        if let Err(err) = sandbox::ensure_credentials_tree(&layout.credentials) {
            sandbox::remove_launch_dir_in(
                &self.private_tmp_base,
                &l.store_dir,
                &l.unit,
                &launch_id,
            );
            return Err(err);
        }
        let ran = match (self.run)(&argv, Instant::now() + START_DEADLINE) {
            Ok(ran) => ran,
            Err(err) => {
                // `systemd-run` itself could not be started, so no unit was.
                sandbox::remove_launch_dir_in(
                    &self.private_tmp_base,
                    &l.store_dir,
                    &l.unit,
                    &launch_id,
                );
                return Err(err);
            }
        };
        if ran.ok() {
            // The manager confirmed this start, so no earlier launch of this
            // unit is running and the directories those launches left can be
            // removed.
            sandbox::remove_unit_launch_dirs_in(
                &self.private_tmp_base,
                &l.store_dir,
                &l.unit,
                Some(&launch_id),
            );
            return Ok(());
        }
        if ran.did_time_out() {
            // The deadline passed with the start unanswered, and the unit may
            // still be activating. It is stopped before the open is answered,
            // so a refused open never leaves an app starting behind it.
            match self.stop(&l.unit) {
                Ok(()) => sandbox::remove_launch_dir_in(
                    &self.private_tmp_base,
                    &l.store_dir,
                    &l.unit,
                    &launch_id,
                ),
                Err(err) => tracing::warn!(
                    unit = %l.unit, error = %err,
                    "an app start that did not finish in time could not be stopped"
                ),
            }
            anyhow::bail!(
                "{} did not report ready within {START_DEADLINE:?} and was stopped",
                l.unit
            );
        }
        // A start the manager refused leaves no process behind.
        sandbox::remove_launch_dir_in(&self.private_tmp_base, &l.store_dir, &l.unit, &launch_id);
        match self.sandbox_journal(&l.unit) {
            Some(sandbox::SandboxJournal::Namespace(line)) => {
                Err(anyhow::Error::new(sandbox::SandboxUnavailable {
                    detail: format!(
                        "{} was not started: the sandbox could not create its namespace ({line})",
                        l.unit
                    ),
                }))
            }
            Some(sandbox::SandboxJournal::Other(line)) => anyhow::bail!(
                "{} was not started: the sandbox refused to build its view: {line}",
                l.unit
            ),
            None => anyhow::bail!(
                "systemd-run --user failed for {} ({})",
                l.unit,
                ran.describe()
            ),
        }
    }

    /// `systemctl stop`, so systemd sends SIGTERM and applies the unit's own
    /// `TimeoutStopSec` before SIGKILL.
    fn stop(&self, unit: &str) -> anyhow::Result<()> {
        if !is_app_unit(unit) {
            anyhow::bail!("{unit:?} is not an app unit name");
        }
        let ran = self.systemctl(
            &["stop", unit, "--no-ask-password"],
            APP_STOP_GRACE + STOP_MARGIN,
        )?;
        if ran.ok() {
            return Ok(());
        }
        // `stop` fails for a unit that is not loaded, which counts as
        // stopped.
        match self.gone(unit) {
            Some(true) => Ok(()),
            _ => anyhow::bail!("systemctl stop {unit} failed ({})", ran.describe()),
        }
    }

    fn is_running(&self, unit: &str) -> bool {
        is_app_unit(unit) && self.gone(unit) == Some(false)
    }

    fn running_units(&self) -> Vec<String> {
        self.units_for_rollout().unwrap_or_default()
    }

    fn units_for_rollout(&self) -> anyhow::Result<Vec<String>> {
        let ran = self.systemctl(
            &[
                "list-units",
                "--plain",
                "--no-legend",
                &format!("{UNIT_PREFIX}*{UNIT_SUFFIX}"),
            ],
            QUERY_DEADLINE,
        )?;
        anyhow::ensure!(
            ran.ok(),
            "could not list App units for shared-slice rollout"
        );
        Ok(ran
            .stdout
            .lines()
            .filter_map(|line| {
                let mut cols = line.split_whitespace();
                let (unit, _load, active) = (cols.next()?, cols.next()?, cols.next()?);
                (is_app_unit(unit) && !matches!(active, "inactive" | "failed"))
                    .then(|| unit.to_string())
            })
            .collect())
    }
}

// ------------------------------------------------------------------ child

/// One child app, as recorded in the state file so that a later `tunel-cp`
/// process can find children an earlier one left running.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChildRecord {
    pub unit: String,
    /// The child's pid, which is also its process group.
    pub pgid: i32,
    /// Field 22 of the leader's `/proc/<pid>/stat`. A pid whose start time
    /// differs is another process, and is never signalled.
    pub start_time: u64,
}

/// Apps as children in process groups of their own, with no confinement.
///
/// Never `PR_SET_PDEATHSIG`: it fires when the spawning *thread* exits, and
/// opens run on worker threads, so it would kill each app as its open
/// finished.
pub struct ChildAppLauncher {
    state_file: PathBuf,
    /// Serialises this instance's read-modify-write of the state file.
    lock: Mutex<()>,
}

impl ChildAppLauncher {
    pub fn new(state_file: PathBuf) -> Self {
        Self {
            state_file,
            lock: Mutex::new(()),
        }
    }

    fn records(&self) -> Vec<ChildRecord> {
        match std::fs::read_to_string(&self.state_file) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|e| {
                tracing::warn!(path = %self.state_file.display(), error = %e, "the app children record could not be read");
                Vec::new()
            }),
            Err(_) => Vec::new(),
        }
    }

    fn save(&self, records: &[ChildRecord]) -> anyhow::Result<()> {
        lockfile::write_replacing(&self.state_file, &serde_json::to_string_pretty(records)?)?;
        Ok(())
    }

    fn live(&self, unit: &str) -> Option<ChildRecord> {
        self.records()
            .into_iter()
            .find(|r| r.unit == unit && leader_alive(r))
    }
}

/// Whether the record's leader is still the process that was recorded, and
/// has not exited.
fn leader_alive(r: &ChildRecord) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{}/stat", r.pgid)) else {
        return false;
    };
    parse_start_ticks(&stat) == Some(r.start_time) && parse_proc_state(&stat) != Some('Z')
}

/// Whether any process is left in the group. A zombie still counts until it
/// is reaped.
fn group_exists(pgid: i32) -> bool {
    // SAFETY: signal 0 delivers no signal and only checks whether the group
    // exists.
    unsafe { libc::killpg(pgid, 0) == 0 }
}

fn signal_group(pgid: i32, signal: i32) {
    // SAFETY: `pgid` was checked against the recorded leader's start time.
    unsafe {
        libc::killpg(pgid, signal);
    }
}

/// Polls until the group is empty or `within` has passed.
fn wait_group_gone(pgid: i32, within: Duration) -> bool {
    let deadline = Instant::now() + within;
    loop {
        if !group_exists(pgid) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

impl AppLauncher for ChildAppLauncher {
    fn start(&self, l: &AppLaunch) -> anyhow::Result<()> {
        use std::os::unix::process::CommandExt;
        sandbox::test_only_refusal(&l.unit)?;
        let _held = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        let mut records = self.records();
        if records.iter().any(|r| r.unit == l.unit && leader_alive(r)) {
            anyhow::bail!("{} is already running", l.unit);
        }
        records.retain(leader_alive);
        let argv = app_command(l)?;
        let Some((program, args)) = argv.split_first() else {
            anyhow::bail!("{} has no command", l.unit);
        };
        let mut child = Command::new(program)
            .args(args)
            .current_dir(&l.spec.folder)
            .envs(app_env(l))
            .stdin(Stdio::null())
            .process_group(0)
            .spawn()
            .map_err(|e| anyhow::anyhow!("{} could not be started: {e}", l.unit))?;
        let pgid = child.id() as i32;
        let start_time = std::fs::read_to_string(format!("/proc/{pgid}/stat"))
            .ok()
            .and_then(|stat| parse_start_ticks(&stat));
        let Some(start_time) = start_time else {
            // The child exited before its start time could be read, so there
            // is no group to record.
            let _ = child.wait();
            anyhow::bail!("{} exited as it started", l.unit);
        };
        records.push(ChildRecord {
            unit: l.unit.clone(),
            pgid,
            start_time,
        });
        if let Err(e) = self.save(&records) {
            signal_group(pgid, libc::SIGKILL);
            let _ = child.wait();
            return Err(e.context(format!(
                "{} could not be recorded, so it was stopped",
                l.unit
            )));
        }
        // Reaped here, so an exited app does not linger as a zombie of this
        // process. The record guards the pid against reuse after that.
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }

    fn stop(&self, unit: &str) -> anyhow::Result<()> {
        let _held = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        let records = self.records();
        if !records.iter().any(|r| r.unit == unit) {
            return Ok(());
        }
        if let Some(r) = records.iter().find(|r| r.unit == unit && leader_alive(r)) {
            signal_group(r.pgid, libc::SIGTERM);
            if !wait_group_gone(r.pgid, APP_STOP_GRACE) {
                signal_group(r.pgid, libc::SIGKILL);
                if !wait_group_gone(r.pgid, KILL_DEADLINE) {
                    anyhow::bail!(
                        "{unit} (process group {}) was still running {KILL_DEADLINE:?} after SIGKILL",
                        r.pgid
                    );
                }
            }
        }
        let remaining: Vec<ChildRecord> = records.into_iter().filter(|r| r.unit != unit).collect();
        self.save(&remaining)
    }

    fn is_running(&self, unit: &str) -> bool {
        self.live(unit).is_some()
    }

    fn running_units(&self) -> Vec<String> {
        self.records()
            .into_iter()
            .filter(leader_alive)
            .map(|r| r.unit)
            .collect()
    }
}

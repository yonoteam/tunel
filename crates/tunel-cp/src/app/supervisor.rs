//! One app at a time: opening it, checking it, and stopping it.
//!
//! Two locks, and neither is held across the other's work in the wrong
//! direction. The **open lock** serialises everything that starts or stops a
//! unit (an open, and every stop handed to a worker), and it owns the port
//! map. The **state lock** guards the bookkeeping the link reader touches
//! (reservations, the running app, the disconnect deadline) and is never held
//! across a start, a stop or a probe, so the reader is never delayed by one.
//!
//! **An open is identified by its generation.** [`AppSupervisor::reserve`]
//! runs on the link reader, in arrival order, before the open's worker is
//! spawned; a later reserve or a close for the same screen cancels it. The
//! worker checks its generation on entry and between every step, and an open
//! that finds itself cancelled stops whatever it started and answers
//! `Superseded`, which the phone has already moved past.
//!
//! **A stop never runs on the caller's thread** unless the caller is an open
//! (which holds the open lock already). `close`, `tick` and `relay_failed`
//! mark the running app as stopping and hand the stop to a thread of its own,
//! which takes the open lock and stops the app only if it is still the same
//! instance: an app restarted by an open in between is not touched.
//!
//! **What tells this side the opener has gone.** `ConnectionGone` from
//! `tunneld` for the opening connection, or the whole link closing. Both start
//! [`APP_DISCONNECT_GRACE`]; any open of the same app within it, from any
//! connection, moves the opener there and clears the deadline, unless that
//! connection has gone too by the time the open ends, when the grace starts
//! again from then. A
//! `ConnectionGone` that `tunneld` drops while the link stays up is not seen
//! here at all, and nothing on this side can tell that connection has gone.

use std::net::{Ipv4Addr, TcpListener};
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use proto::app::AppRefusal;

use super::launch::{is_app_unit, unit_for_port, AppLaunch, AppLauncher};
use super::manifest::{self, AppKind, ManifestError};
use super::ports::{Assigned, PortMap};
use super::probe;
use crate::launcher::ResidentLimits;

/// How long a started app has to accept a connection on its port.
pub const APP_READY_DEADLINE: Duration = Duration::from_secs(20);
/// How long an app keeps running after its opener's connection, or the whole
/// link to `tunneld`, goes away: a phone in a pocket or out of signal.
pub const APP_DISCONNECT_GRACE: Duration = Duration::from_secs(60);

/// The updater's staging socket. A resident may reach it on purpose, to
/// deliver a deploy it built; an app has no such purpose, so its unit hides it.
pub const UPDATER_STAGE_SOCKET: &str = "/run/tunel-updated/stage.sock";

/// Where the supervisor reads the time, so a test can move it.
pub type Clock = Arc<dyn Fn() -> Instant + Send + Sync>;

/// The real clock.
pub fn system_clock() -> Clock {
    Arc::new(Instant::now)
}

/// What the daemon's owner chooses about apps: how they run, which public
/// ports they may have, and the clock.
#[derive(Clone)]
pub struct AppConfig {
    pub launcher: Arc<dyn AppLauncher>,
    pub ports: RangeInclusive<u16>,
    pub clock: Clock,
    /// The `tunel-sandbox` an app unit is started through:
    /// [`crate::sandbox_policy::DEFAULT_SANDBOX_BIN`] unless a test says
    /// otherwise.
    pub sandbox_bin: PathBuf,
}

impl AppConfig {
    pub fn new(launcher: Arc<dyn AppLauncher>, ports: RangeInclusive<u16>) -> Self {
        Self {
            launcher,
            ports,
            clock: system_clock(),
            sandbox_bin: PathBuf::from(crate::sandbox_policy::DEFAULT_SANDBOX_BIN),
        }
    }

    /// Opens no app: every open is refused `start-failed`, and nothing is
    /// ever listed as running. For a control plane built without saying how
    /// apps run.
    pub fn none() -> Self {
        Self::new(Arc::new(NoApps), proto::app::APP_PORTS)
    }
}

/// The launcher of [`AppConfig::none`].
struct NoApps;

impl AppLauncher for NoApps {
    fn start(&self, l: &AppLaunch) -> anyhow::Result<()> {
        anyhow::bail!(
            "{} was not started: this control plane was built to run no apps",
            l.unit
        )
    }

    fn stop(&self, _unit: &str) -> anyhow::Result<()> {
        Ok(())
    }

    fn is_running(&self, _unit: &str) -> bool {
        false
    }

    fn running_units(&self) -> Vec<String> {
        Vec::new()
    }
}

/// What every app unit shares, taken from the control plane's own config.
#[derive(Debug, Clone)]
pub struct AppUnits {
    pub tunel_cp_bin: PathBuf,
    pub control_paths: Vec<PathBuf>,
    pub limits: ResidentLimits,
    pub home: PathBuf,
    /// Where the folder-to-port map is kept.
    pub store_dir: PathBuf,
}

/// The paths an app unit cannot reach: a resident's control paths, and also
/// the adapter socket itself (an app has no trace to send) and the updater's
/// staging socket.
pub fn app_control_paths(
    tunnel_socket: &Path,
    registry_path: &Path,
    store_dir: &Path,
    adapter_socket: &Path,
) -> Vec<PathBuf> {
    let mut paths =
        crate::launcher::control_paths(tunnel_socket, registry_path, store_dir, adapter_socket);
    paths.push(adapter_socket.to_path_buf());
    paths.push(PathBuf::from(UPDATER_STAGE_SOCKET));
    paths
}

/// One open, as the command layer hands it over.
#[derive(Debug, Clone)]
pub struct OpenRequest {
    pub device_id: String,
    pub conn: u64,
    /// The session's working directory, which `requested` is relative to.
    pub root: PathBuf,
    pub requested: String,
    pub tunel_origin: String,
    pub screen: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opened {
    pub name: String,
    pub port: u16,
    /// Whether this open started the process, so the frame must load afresh.
    pub started: bool,
}

struct Running {
    /// The generation of the open that started it.
    instance: u64,
    unit: String,
    folder: PathBuf,
    /// With `folder`, what an open must name to reuse it: another page in the
    /// same folder is another app.
    kind: AppKind,
    public_port: u16,
    opener_conn: u64,
    opener_device: String,
    /// The screen of the latest open that started or reused it.
    screen: String,
    /// A stop has been handed to a worker; no open may reuse it.
    stopping: bool,
}

struct Reservation {
    generation: u64,
    screen: String,
    cancelled: bool,
}

/// The open in progress, so a disconnect that lands before it finishes is
/// not lost.
struct Opening {
    generation: u64,
    conn: u64,
    gone: bool,
}

#[derive(Default)]
struct State {
    generation: u64,
    reservation: Option<Reservation>,
    running: Option<Running>,
    opening: Option<Opening>,
    deadline: Option<Instant>,
    /// `stop_all_on_start` has not finished.
    sweeping: bool,
}

impl State {
    fn live(&self, generation: u64) -> bool {
        self.reservation
            .as_ref()
            .is_some_and(|r| r.generation == generation && !r.cancelled)
    }

    /// The earlier of the deadline already set and `at`: a second reason to
    /// stop does not extend the first one's grace.
    fn stop_by(&mut self, at: Instant) {
        self.deadline = Some(self.deadline.map_or(at, |d| d.min(at)));
    }
}

type Hook = Arc<dyn Fn() + Send + Sync>;

struct Inner {
    launcher: Arc<dyn AppLauncher>,
    clock: Clock,
    range: RangeInclusive<u16>,
    sandbox_bin: PathBuf,
    units: AppUnits,
    /// Tells `tunneld` the public port is free.
    stopped: Arc<dyn Fn(u16) + Send + Sync>,
    /// Opened at the first open, so a one-shot command never reads it.
    open_lock: Mutex<Option<PortMap>>,
    state: Mutex<State>,
    sweep_done: Condvar,
    before_open: Mutex<Option<Hook>>,
    resident_safety: Mutex<Option<Arc<crate::resident_slice::ResidentSafety>>>,
}

/// See the module documentation.
pub struct AppSupervisor {
    inner: Arc<Inner>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl AppSupervisor {
    /// Snapshot only: disk sampling never holds the App lock across I/O.
    pub fn disk_roots(&self) -> Vec<PathBuf> {
        lock(&self.inner.state)
            .running
            .as_ref()
            .map(|r| vec![r.folder.clone()])
            .unwrap_or_default()
    }

    pub fn new(
        config: AppConfig,
        units: AppUnits,
        stopped: Arc<dyn Fn(u16) + Send + Sync>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                launcher: config.launcher,
                clock: config.clock,
                range: config.ports,
                sandbox_bin: config.sandbox_bin,
                units,
                stopped,
                open_lock: Mutex::new(None),
                state: Mutex::new(State::default()),
                sweep_done: Condvar::new(),
                before_open: Mutex::new(None),
                resident_safety: Mutex::new(None),
            }),
        }
    }

    /// Takes a new generation for an open from `screen`, cancelling any open
    /// still pending. Runs on the link reader: no I/O.
    pub fn reserve(&self, screen: &str) -> u64 {
        let mut st = lock(&self.inner.state);
        st.generation += 1;
        let generation = st.generation;
        st.reservation = Some(Reservation {
            generation,
            screen: screen.to_string(),
            cancelled: false,
        });
        generation
    }

    /// Installs the same startup admission decision used by residents.
    pub fn set_resident_safety(&self, safety: Arc<crate::resident_slice::ResidentSafety>) {
        *lock(&self.inner.resident_safety) = Some(safety);
    }

    /// Existing per-App graceful stop, followed by the caller's shared-slice
    /// containment. Emergency publication has already fenced new opens.
    pub(crate) fn stop_for_disk_emergency(&self) {
        let inner = &self.inner;
        let _open = lock(&inner.open_lock);
        let known = {
            let mut state = lock(&inner.state);
            state.generation += 1;
            state.deadline = None;
            state.running.take()
        };
        // The known relay must be withdrawn even if unit discovery fails.
        if let Some(running) = &known {
            inner.stop_unit(&running.unit, running.public_port);
        }
        match inner.launcher.units_for_rollout() {
            Ok(units) => {
                for unit in units {
                    if known.as_ref().is_some_and(|running| running.unit == unit) {
                        continue;
                    }
                    if let Some(port) = port_of_unit(&unit) {
                        inner.stop_unit(&unit, port);
                    }
                }
            }
            Err(error) => tracing::error!(%error, "could not list Apps during disk emergency"),
        }
    }

    /// Opens the app `req` names, for the open reserved as `generation`.
    pub fn open(
        &self,
        generation: u64,
        req: OpenRequest,
    ) -> Result<Opened, (AppRefusal, Option<String>)> {
        self.inner.open(generation, req)
    }

    /// The phone left `screen`. Cancels a pending open from it, and stops the
    /// running app if that screen is the one showing it. Runs on the link
    /// reader; any stop runs on a worker.
    pub fn close(&self, screen: &str) {
        let instance = {
            let mut st = lock(&self.inner.state);
            if let Some(r) = st.reservation.as_mut().filter(|r| r.screen == screen) {
                r.cancelled = true;
            }
            take_for_stop(&mut st, |r| r.screen == screen)
        };
        if let Some(instance) = instance {
            self.inner.hand_stop(instance, "the phone left its screen");
        }
    }

    /// A connection closed. If it opened the running app (or the open in
    /// progress), the app stops once [`APP_DISCONNECT_GRACE`] passes.
    pub fn connection_gone(&self, conn: u64) {
        let at = (self.inner.clock)() + APP_DISCONNECT_GRACE;
        let mut st = lock(&self.inner.state);
        if st
            .running
            .as_ref()
            .is_some_and(|r| r.opener_conn == conn && !r.stopping)
        {
            st.stop_by(at);
        }
        if let Some(o) = st.opening.as_mut().filter(|o| o.conn == conn) {
            o.gone = true;
        }
    }

    /// The link to `tunneld` closed, which closes every connection without a
    /// `ConnectionGone`. Starts the grace.
    pub fn link_lost(&self) {
        let at = (self.inner.clock)() + APP_DISCONNECT_GRACE;
        let mut st = lock(&self.inner.state);
        if st.running.as_ref().is_some_and(|r| !r.stopping) {
            st.stop_by(at);
        }
        if let Some(o) = st.opening.as_mut() {
            o.gone = true;
        }
    }

    /// `tunneld` could not relay `port`; stop the app holding it.
    pub fn relay_failed(&self, port: u16) {
        let instance = take_for_stop(&mut lock(&self.inner.state), |r| r.public_port == port);
        if let Some(instance) = instance {
            self.inner.hand_stop(instance, "tunneld could not relay it");
        }
    }

    /// Stops the running app once the disconnect deadline has passed.
    pub fn tick(&self) {
        let now = (self.inner.clock)();
        let instance = {
            let mut st = lock(&self.inner.state);
            match st.deadline {
                Some(d) if now >= d => {
                    st.deadline = None;
                    take_for_stop(&mut st, |_| true)
                }
                _ => None,
            }
        };
        if let Some(instance) = instance {
            self.inner
                .hand_stop(instance, "its opener stayed away past the grace");
        }
    }

    /// Stops every app unit the launcher lists, on a thread of its own: a
    /// unit left by a previous control plane holds a port and is supervised
    /// by nobody. An open waits for this before it starts a unit.
    pub fn stop_all_on_start(&self) {
        lock(&self.inner.state).sweeping = true;
        let inner = self.inner.clone();
        std::thread::spawn(move || {
            let _done = SweepDone(&inner);
            let units = match inner.launcher.units_for_rollout() {
                Ok(units) => units,
                Err(error) => {
                    if let Some(safety) = lock(&inner.resident_safety).as_ref() {
                        safety.refuse();
                    }
                    tracing::error!(%error, "could not inspect Apps for shared-slice rollout; launches refused");
                    return;
                }
            };
            let mut still_running = Vec::new();
            for unit in units {
                match port_of_unit(&unit) {
                    Some(port) => {
                        tracing::info!(unit, "stopping an app left by a previous control plane");
                        if !inner.stop_unit(&unit, port) {
                            still_running.push(unit.clone());
                            if let Some(safety) = lock(&inner.resident_safety).as_ref() {
                                safety.refuse();
                            }
                        }
                    }
                    None => {
                        tracing::warn!(unit, "an app unit name carries no port; left alone");
                        still_running.push(unit.clone());
                    }
                }
            }
            inner.sweep_app_launch_dirs(&still_running);
            if let Some(safety) = lock(&inner.resident_safety).as_ref() {
                safety.finish_rollout();
            }
        });
    }

    /// Runs `hook` at the start of every open, before anything is checked.
    pub fn set_before_open(&self, hook: Option<Hook>) {
        *lock(&self.inner.before_open) = hook;
    }
}

/// Marks the running app stopping when `which` matches it, answering its
/// instance for the stop to hand off.
fn take_for_stop(st: &mut State, which: impl Fn(&Running) -> bool) -> Option<u64> {
    let r = st.running.as_mut().filter(|r| !r.stopping && which(r))?;
    r.stopping = true;
    let instance = r.instance;
    st.deadline = None;
    Some(instance)
}

/// Whether a start failed because the sandbox on this server cannot be used:
/// missing, of another interface version, or refused its namespace.
fn sandbox_unavailable(e: &anyhow::Error) -> bool {
    e.chain()
        .any(|cause| cause.is::<crate::sandbox_policy::SandboxUnavailable>())
}

fn port_of_unit(unit: &str) -> Option<u16> {
    let port = unit
        .strip_prefix("tunel-app-")?
        .strip_suffix(".service")?
        .parse()
        .ok()?;
    is_app_unit(unit).then_some(port)
}

/// Ends the startup sweep however it ends, a panic included: an open waits
/// for it holding the open lock, so a sweep left marked running would block
/// every open, and every stop behind them, for the daemon's lifetime.
struct SweepDone<'a>(&'a Inner);

impl Drop for SweepDone<'_> {
    fn drop(&mut self) {
        lock(&self.0.state).sweeping = false;
        self.0.sweep_done.notify_all();
    }
}

/// Clears the open in progress however the open ends.
struct OpeningGuard<'a>(&'a Inner);

impl Drop for OpeningGuard<'_> {
    fn drop(&mut self) {
        lock(&self.0.state).opening = None;
    }
}

impl Inner {
    fn live(&self, generation: u64) -> bool {
        lock(&self.state).live(generation)
    }

    fn still_live(&self, generation: u64) -> Result<(), (AppRefusal, Option<String>)> {
        if self.live(generation) {
            Ok(())
        } else {
            Err((AppRefusal::Superseded, None))
        }
    }

    fn open(
        &self,
        generation: u64,
        req: OpenRequest,
    ) -> Result<Opened, (AppRefusal, Option<String>)> {
        let hook = lock(&self.before_open).clone();
        if let Some(hook) = hook {
            hook();
        }
        let mut ports = lock(&self.open_lock);
        {
            let mut st = lock(&self.state);
            if !st.live(generation) {
                return Err((AppRefusal::Superseded, None));
            }
            st.opening = Some(Opening {
                generation,
                conn: req.conn,
                gone: false,
            });
        }
        let _opening = OpeningGuard(self);

        let _resource_admission = lock(&self.resident_safety)
            .as_ref()
            .map(|s| s.admit())
            .transpose()
            .map_err(|error| {
                (
                    match crate::resident_slice::admission_refusal_word(&error) {
                        "disk-emergency" => AppRefusal::DiskEmergency,
                        "disk-safety-unavailable" => AppRefusal::DiskSafetyUnavailable,
                        _ => AppRefusal::ResourceSafetyUnavailable,
                    },
                    None,
                )
            })?;

        let spec = manifest::load(&req.root, &req.requested).map_err(|e| match e {
            ManifestError::NotAnApp => (AppRefusal::NotAnApp, None),
            ManifestError::Bad(detail) => (AppRefusal::BadManifest, Some(detail)),
        })?;
        let running_port = lock(&self.state).running.as_ref().map(|r| r.public_port);
        let Assigned { port, reassigned } = self
            .port_for(&mut ports, &spec.folder, spec.from_manifest, running_port)
            .ok_or((AppRefusal::NoFreePort, None))?;
        let unit = unit_for_port(port);
        self.still_live(generation)?;

        // The same app, still running: move it to this opener.
        let reusable = lock(&self.state)
            .running
            .as_ref()
            .filter(|r| r.folder == spec.folder && r.kind == spec.kind && !r.stopping)
            .map(|r| (r.instance, r.unit.clone()));
        if let Some((instance, running_unit)) = reusable {
            if self.launcher.is_running(&running_unit) {
                let mut st = lock(&self.state);
                if !st.live(generation) {
                    return Err((AppRefusal::Superseded, None));
                }
                if let Some(r) = st
                    .running
                    .as_mut()
                    .filter(|r| r.instance == instance && !r.stopping)
                {
                    r.opener_conn = req.conn;
                    r.opener_device = req.device_id.clone();
                    r.screen = req.screen.clone();
                    // The new opener's connection may already have closed
                    // while this open ran; that disconnect was noted only on
                    // the open, because the app's opener was another
                    // connection then.
                    let gone = st
                        .opening
                        .as_ref()
                        .is_some_and(|o| o.generation == generation && o.gone);
                    st.deadline = gone.then(|| (self.clock)() + APP_DISCONNECT_GRACE);
                    tracing::info!(
                        unit = running_unit,
                        conn = req.conn,
                        "an open reused the running app"
                    );
                    return Ok(Opened {
                        name: spec.name,
                        port,
                        started: false,
                    });
                }
            }
        }

        self.wait_for_sweep();
        let previous = {
            let mut st = lock(&self.state);
            st.deadline = None;
            st.running.take()
        };
        if let Some(previous) = previous {
            self.stop_unit(&previous.unit, previous.public_port);
        }
        // A unit left by a previous control plane, or one that died and was
        // collected under another record.
        if self.launcher.is_running(&unit) {
            self.stop_unit(&unit, port);
        }
        self.still_live(generation)?;

        let loopback = proto::app::loopback_port(port);
        if let Err(e) = TcpListener::bind((Ipv4Addr::LOCALHOST, loopback)) {
            tracing::warn!(port, loopback, error = %e, "an app's loopback port is held by something else");
            return Err((AppRefusal::PortUnavailable, None));
        }
        let Some(app_origin) = proto::app::app_origin(&req.tunel_origin, port) else {
            tracing::warn!(
                tunel_origin = req.tunel_origin,
                "tunneld's origin names no host; no app was started"
            );
            return Err((AppRefusal::StartFailed, None));
        };
        let launch = AppLaunch {
            unit: unit.clone(),
            spec: spec.clone(),
            loopback_port: loopback,
            app_origin: app_origin.clone(),
            tunel_cp_bin: self.units.tunel_cp_bin.clone(),
            control_paths: self.units.control_paths.clone(),
            limits: self.units.limits.clone(),
            home: self.units.home.clone(),
            reassigned,
            store_dir: self.units.store_dir.clone(),
            sandbox_bin: self.sandbox_bin.clone(),
        };
        if lock(&self.resident_safety)
            .as_ref()
            .is_some_and(|s| !s.allowed())
        {
            return Err((AppRefusal::ResourceSafetyUnavailable, None));
        }
        if let Err(e) = self.launcher.start(&launch) {
            self.stop_unit(&unit, port);
            if sandbox_unavailable(&e) {
                // The operator's to fix at the desk, by running the installer
                // again; the app was never started some other way. The phone
                // is told so in the same sentence a resident launch gets.
                tracing::error!(unit, error = %format!("{e:#}"), "an app could not be started: the sandbox cannot be used");
                return Err((
                    AppRefusal::StartFailed,
                    Some(crate::daemon::launch_refusal::SANDBOX.to_string()),
                ));
            }
            tracing::warn!(unit, error = %format!("{e:#}"), "an app could not be started");
            return Err((AppRefusal::StartFailed, None));
        }

        let checked = probe::wait_ready_by(
            loopback,
            APP_READY_DEADLINE,
            &*self.clock,
            || self.launcher.is_running(&unit),
            || !self.live(generation),
        )
        .and_then(|()| {
            if probe::listens_beyond_loopback(loopback) {
                Err(AppRefusal::ListensBeyondLoopback)
            } else {
                Ok(())
            }
        })
        .and_then(|()| {
            if self.live(generation) {
                probe::check_entry(loopback, &app_origin, &req.tunel_origin)
            } else {
                Err(AppRefusal::Superseded)
            }
        });
        if let Err(refusal) = checked {
            tracing::info!(
                unit,
                refusal = refusal.as_wire(),
                "an app that was started did not open; stopping it"
            );
            self.stop_unit(&unit, port);
            return Err((refusal, None));
        }

        let opened = {
            let mut st = lock(&self.state);
            if st.live(generation) {
                let gone = st
                    .opening
                    .as_ref()
                    .is_some_and(|o| o.generation == generation && o.gone);
                st.running = Some(Running {
                    instance: generation,
                    unit: unit.clone(),
                    folder: spec.folder.clone(),
                    kind: spec.kind.clone(),
                    public_port: port,
                    opener_conn: req.conn,
                    opener_device: req.device_id.clone(),
                    screen: req.screen.clone(),
                    stopping: false,
                });
                st.deadline = gone.then(|| (self.clock)() + APP_DISCONNECT_GRACE);
                true
            } else {
                false
            }
        };
        if !opened {
            self.stop_unit(&unit, port);
            return Err((AppRefusal::Superseded, None));
        }
        if let Some(map) = ports.as_mut() {
            map.clear_reassigned(&spec.folder);
        }
        tracing::info!(unit, port, reassigned, conn = req.conn, "an app opened");
        Ok(Opened {
            name: spec.name,
            port,
            started: true,
        })
    }

    fn port_for(
        &self,
        ports: &mut Option<PortMap>,
        folder: &Path,
        manifest: bool,
        running_port: Option<u16>,
    ) -> Option<Assigned> {
        ports
            .get_or_insert_with(|| PortMap::open(&self.units.store_dir, self.range.clone()))
            .port_for(folder, manifest, running_port)
    }

    fn wait_for_sweep(&self) {
        let mut st = lock(&self.state);
        while st.sweeping {
            st = self.sweep_done.wait(st).unwrap_or_else(|p| p.into_inner());
        }
    }

    /// Stops `instance` on a thread of its own, if it is still the running
    /// app when the open lock is free.
    fn hand_stop(self: &Arc<Self>, instance: u64, why: &'static str) {
        let inner = self.clone();
        std::thread::spawn(move || {
            let _held = lock(&inner.open_lock);
            let taken = {
                let mut st = lock(&inner.state);
                match &st.running {
                    Some(r) if r.instance == instance => st.running.take(),
                    _ => None,
                }
            };
            if let Some(r) = taken {
                tracing::info!(
                    unit = r.unit,
                    device = r.opener_device,
                    why,
                    "stopping an app"
                );
                inner.stop_unit(&r.unit, r.public_port);
            }
        });
    }

    /// Stops `unit` and tells `tunneld` its port is free, whether or not the
    /// stop succeeded: a listener kept would relay to whatever holds the port.
    ///
    /// A confirmed stop also removes every launch directory of the unit (its
    /// policy and its tmp): nothing can be running in them any more, and the
    /// unit's name is reused by the next app opened on its port, which must
    /// meet a tmp of its own. A stop that failed keeps them.
    fn stop_unit(&self, unit: &str, public_port: u16) -> bool {
        let stopped = self.launcher.stop(unit);
        match &stopped {
            Ok(()) => crate::sandbox_policy::remove_unit_launch_dirs_in(
                self.launcher.private_tmp_base(),
                &self.units.store_dir,
                unit,
                None,
            ),
            Err(e) => tracing::warn!(unit, error = %e, "an app could not be stopped"),
        }
        (self.stopped)(public_port);
        stopped.is_ok()
    }

    /// At startup, once every app unit the launcher listed has been stopped:
    /// removes the launch directories of every app unit but `still_running`
    /// (those whose stop failed). A reboot or a crashed control plane leaves
    /// them behind. Opens wait for the startup sweep, so no launch can be
    /// preparing one meanwhile.
    fn sweep_app_launch_dirs(&self, still_running: &[String]) {
        crate::sandbox_policy::sweep_launch_dirs_in(
            self.launcher.private_tmp_base(),
            &self.units.store_dir,
            |unit| is_app_unit(unit) && !still_running.iter().any(|u| u == unit),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::DirBuilderExt as _;

    struct EmergencyApps {
        fail: bool,
        calls: Arc<Mutex<Vec<String>>>,
    }

    impl AppLauncher for EmergencyApps {
        fn start(&self, _: &AppLaunch) -> anyhow::Result<()> {
            panic!("no start")
        }
        fn stop(&self, unit: &str) -> anyhow::Result<()> {
            lock(&self.calls).push(format!("stop:{unit}"));
            if self.fail {
                anyhow::bail!("stop failed")
            }
            Ok(())
        }
        fn is_running(&self, _: &str) -> bool {
            true
        }
        fn running_units(&self) -> Vec<String> {
            panic!("use fallible listing")
        }
        fn units_for_rollout(&self) -> anyhow::Result<Vec<String>> {
            lock(&self.calls).push("list".into());
            if self.fail {
                anyhow::bail!("listing failed")
            }
            Ok(vec![unit_for_port(8601), unit_for_port(8602)])
        }
    }

    fn emergency_app(fail: bool) -> (AppSupervisor, Arc<Mutex<Vec<String>>>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let withdrawn = calls.clone();
        let app = AppSupervisor::new(
            AppConfig::new(
                Arc::new(EmergencyApps {
                    fail,
                    calls: calls.clone(),
                }),
                8601..=8602,
            ),
            AppUnits {
                tunel_cp_bin: "unused".into(),
                control_paths: vec![],
                limits: ResidentLimits::default(),
                home: "unused".into(),
                store_dir: "unused".into(),
            },
            Arc::new(move |port| lock(&withdrawn).push(format!("withdraw:{port}"))),
        );
        let mut state = lock(&app.inner.state);
        state.running = Some(Running {
            instance: 0,
            unit: unit_for_port(8601),
            folder: "unused".into(),
            kind: AppKind::Static {
                entry: "index.html".into(),
            },
            public_port: 8601,
            opener_conn: 1,
            opener_device: "device".into(),
            screen: "screen".into(),
            stopping: false,
        });
        state.deadline = Some(Instant::now());
        drop(state);
        (app, calls)
    }

    /// Lists `listed`; a stop of any unit in `failing` fails.
    struct SweepApps {
        base: PathBuf,
        listed: Vec<String>,
        failing: Vec<String>,
    }

    impl AppLauncher for SweepApps {
        fn private_tmp_base(&self) -> &Path {
            &self.base
        }
        fn start(&self, _: &AppLaunch) -> anyhow::Result<()> {
            panic!("no start")
        }
        fn stop(&self, unit: &str) -> anyhow::Result<()> {
            if self.failing.iter().any(|u| u == unit) {
                anyhow::bail!("stop failed")
            }
            Ok(())
        }
        fn is_running(&self, _: &str) -> bool {
            false
        }
        fn running_units(&self) -> Vec<String> {
            self.listed.clone()
        }
    }

    fn scratch() -> tempfile::TempDir {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp/sup");
        std::fs::create_dir_all(&root).unwrap();
        tempfile::tempdir_in(root).unwrap()
    }

    fn sweep_app(store: &Path, launcher: SweepApps) -> AppSupervisor {
        AppSupervisor::new(
            AppConfig::new(Arc::new(launcher), 8601..=8604),
            AppUnits {
                tunel_cp_bin: "unused".into(),
                control_paths: vec![],
                limits: ResidentLimits::default(),
                home: "unused".into(),
                store_dir: store.to_path_buf(),
            },
            Arc::new(|_| {}),
        )
    }

    /// A launch directory with something in its tmp, as a running app leaves.
    fn leave_launch_dir(store: &Path, unit: &str) -> PathBuf {
        let dir = crate::sandbox_policy::unit_dir_in(store, store, unit)
            .unwrap()
            .join("1-a");
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir.join("tmp"))
            .unwrap();
        std::fs::write(dir.join("tmp/left"), "x").unwrap();
        crate::sandbox_policy::unit_dir_in(store, store, unit).unwrap()
    }

    /// The unit's name is reused by the next app opened on its port, so a
    /// confirmed stop is what lets that one meet a tmp of its own. A stop
    /// that failed may leave the app running in it, so the tmp stays.
    #[test]
    fn a_confirmed_stop_removes_the_units_launch_directories_and_a_failed_one_keeps_them() {
        let store = scratch();
        let stopped = leave_launch_dir(store.path(), &unit_for_port(8601));
        let failed = leave_launch_dir(store.path(), &unit_for_port(8602));
        let app = sweep_app(
            store.path(),
            SweepApps {
                base: store.path().to_path_buf(),
                listed: vec![],
                failing: vec![unit_for_port(8602)],
            },
        );
        assert!(app.inner.stop_unit(&unit_for_port(8601), 8601));
        assert!(!app.inner.stop_unit(&unit_for_port(8602), 8602));
        assert!(!stopped.exists(), "the stopped app's tmp is left");
        assert!(
            failed.exists(),
            "a tmp an app may still be using was removed"
        );
    }

    /// At startup every listed app unit is stopped, and then every app
    /// unit's launch directories go but those of a unit whose stop failed. A
    /// resident's are the resident sweep's, never this one's.
    #[test]
    fn startup_removes_the_launch_directories_of_app_units_that_are_gone() {
        let store = scratch();
        let listed_stopped = leave_launch_dir(store.path(), &unit_for_port(8601));
        let listed_failed = leave_launch_dir(store.path(), &unit_for_port(8602));
        let unlisted = leave_launch_dir(store.path(), &unit_for_port(8603));
        let resident = leave_launch_dir(store.path(), "resident-m1.service");
        let app = sweep_app(
            store.path(),
            SweepApps {
                base: store.path().to_path_buf(),
                listed: vec![unit_for_port(8601), unit_for_port(8602)],
                failing: vec![unit_for_port(8602)],
            },
        );
        app.stop_all_on_start();
        app.inner.wait_for_sweep();
        assert!(!listed_stopped.exists(), "a stopped unit's tmp is left");
        assert!(!unlisted.exists(), "a gone unit's tmp is left");
        assert!(
            listed_failed.exists(),
            "a unit whose stop failed lost its tmp"
        );
        assert!(resident.exists(), "the app sweep removed a resident's tmp");
    }

    #[test]
    fn emergency_stops_known_app_and_withdraws_once_even_if_stop_and_listing_fail() {
        let (app, calls) = emergency_app(true);
        app.stop_for_disk_emergency();
        assert_eq!(
            *lock(&calls),
            ["stop:tunel-app-8601.service", "withdraw:8601", "list"]
        );
        let state = lock(&app.inner.state);
        assert!(state.running.is_none());
        assert!(state.deadline.is_none());
    }

    #[test]
    fn emergency_listing_does_not_stop_or_withdraw_known_app_twice() {
        let (app, calls) = emergency_app(false);
        app.stop_for_disk_emergency();
        assert_eq!(
            *lock(&calls),
            [
                "stop:tunel-app-8601.service",
                "withdraw:8601",
                "list",
                "stop:tunel-app-8602.service",
                "withdraw:8602"
            ]
        );
        assert!(lock(&app.inner.state).running.is_none());
    }
}

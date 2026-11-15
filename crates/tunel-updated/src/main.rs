//! `tunel-updated`'s entrypoint: the daemon (`run`), the desk trust ceremony
//! (`trust`), and an audit listing (`list`). See `crates/tunel-updated/src/
//! lib.rs` for what this daemon is and why it runs as root; this file is
//! only the wiring — binding the three sockets, running the two sweeps
//! earlier tasks left unwired, and deciding what a shutdown signal does.
//!
//! ## Socket ownership and modes — read before changing any of them
//!
//! Every socket is bound owner-only at creation (`bind_narrowed` sets the
//! process umask to `0o077` around the bind itself — see that function's own
//! doc comment for the window this closes) and then narrowed to its real
//! mode, group-narrowed the same way `crates/tunneld/src/app.rs::
//! narrow_cp_socket_group` narrows `cp.sock` — reimplemented locally rather
//! than shared, for the reason `crate::bundle`'s and `crate::stage`'s own
//! module docs already give for this crate: `tunel-updated` is root-owned
//! and deliberately does not depend on `tunel-cp` or `tunneld`.
//!
//! - **`card.sock` is `0660 root:tunneld`** — reachable by the `tunneld`
//!   service user and by nothing running as the operator, residents
//!   included. This is the whole of `card.sock`'s authentication; see
//!   `crate::card`'s module doc for what still stands even if this mode were
//!   ever misconfigured. Getting this group wrong (in particular, using
//!   `tunel-link` here instead of `tunneld`) would hand the card channel to
//!   every resident — the exact mistake this comment exists to prevent a
//!   future edit from making.
//! - **`stage.sock` is `0660 root:tunel-link`** — the group the operator's
//!   own account (and therefore every resident, since a
//!   resident is not sandboxed from the operator) already belongs to,
//!   matching the design proposal's own statement that this socket is
//!   deliberately open to residents, since residents are what build the
//!   software this daemon installs.
//! - **`admin.sock` is `0600`, root-owned, no group at all** — see
//!   `crate::admin`'s module doc for why it exists: `trust`/`list` route
//!   through it instead of opening the store directly
//!   whenever the daemon is running. Every caller already has to be root
//!   (via `prompt_pswd`) to reach this store's directory in the first place,
//!   so there is no group to widen it to — narrower than the other two is
//!   the point, not an oversight.
//!
//! Neither chown (for the two group-narrowed sockets) is fatal on failure: a
//! development checkout has neither group, and nothing there is trying to
//! reach either socket across a user boundary in the first place — matching
//! `narrow_cp_socket_group`'s own precedent. On an installed host where the
//! group is missing, that is an unambiguously broken install and is logged
//! at `error`, not `warn`.
//!
//! ## Startup order
//!
//! 1. Open the [`Store`] (creates the on-disk layout on a first run; blocks
//!    on the whole-directory lock otherwise — see that module's own doc for
//!    why only one process may hold it at a time). This is the **only**
//!    `Store::open` call in the daemon's whole lifetime; `admin.sock`
//!    answers `trust`/`list` from this same open store instead of each
//!    opening its own — see `crate::admin`'s module doc.
//! 2. Run the two sweeps earlier tasks built and left unwired because this
//!    daemon did not exist yet: [`Store::sweep_orphaned_bundles`] (a bundle
//!    a hard kill or power loss left in `staged/` with no `.meta` to claim
//!    it) and [`install::sweep_stale_install_scratch`] (an extraction
//!    directory the same kind of crash orphaned mid-install). Both run once,
//!    here, before any socket is bound — matching the precedent
//!    `crate::stage::sweep_stale_scratch_files` already sets for its own
//!    scratch space (called once at that server's own startup). A third
//!    sweep, [`stage::sweep_stale_scratch_files`], is **not** called again
//!    here: `stage::serve_stage_with_config_and_gate` already calls it at
//!    its own startup, and running it twice would just be redundant.
//! 3. Bind `card.sock`, `stage.sock`, then `admin.sock` — order between them
//!    does not matter functionally (no server's startup depends on another
//!    being up), but binding all three before spawning any of them means a
//!    failure to bind one aborts startup before anything has begun accepting
//!    connections on the others.
//! 4. Construct **one** cross-socket gate (`Arc<std::sync::Mutex<()>>`) and
//!    hand it to both `card::serve_card_with_config_and_gate` and `stage::
//!    serve_stage_with_config_and_gate` — see `crate::
//!    stage::serve_stage_with_config_and_gate`'s doc comment for the
//!    corruption window a `cancel` racing `card.sock`'s `consume_pending`
//!    could otherwise open.
//! 5. Start the watchdog's supervisor on a thread of its own
//!    (`tunel_updated::watchdog::Watchdog::run_supervisor`): it settles
//!    whatever `watchdog.json` a previous run left, then enforces the commit
//!    deadline.
//! 6. Spawn all three servers as background tasks and wait for a shutdown
//!    signal.
//!
//! ## Shutdown
//!
//! On `SIGINT` or `SIGTERM`, [`run`] simply stops waiting and returns — it
//! does not abort either server task, does not close the sockets itself
//! (dropping the `UnixListener`s does that), and does not attempt to cancel
//! anything already running inside a `spawn_blocking` call.
//!
//! **The guarantee this rests on is narrower than "any signal mid-`Response`
//! is safe", and is stated at that narrower width deliberately — a
//! standalone probe (outside this crate; see the task report) proved the
//! line precisely rather than assuming it from Tokio's docs.** Dropping a
//! multi-thread `Runtime` blocks the calling thread until every
//! `spawn_blocking` closure **already running** finishes on its own — but an
//! ordinary spawned async task that has **not yet** reached its own
//! `spawn_blocking` call when the runtime is dropped is simply cancelled at
//! its next await point and never makes that call at all, leaving no trace.
//! `crates/tunel-updated/tests/card.rs::
//! dropping_the_runtime_after_the_blocking_install_has_started_lets_it_finish`
//! pins the guaranteed half directly against this daemon's own
//! `card::run_response` code path, and is deliberately built to land in the
//! guaranteed case (it polls for `verify_deploy`'s own `Approved` log entry —
//! proof the blocking closure has started — before dropping the runtime)
//! rather than claim anything about the case that is not guaranteed.
//!
//! **What this means for each of the three cases the task brief names:**
//!
//! - **A pending stage** is exactly the on-disk state
//!   [`Store::record_stage`] already leaves durable — `staged/<id>.bundle`
//!   plus `staged/<id>.meta` — and needs no shutdown-time handling at all;
//!   it survives a restart by construction (this is one of this task's own
//!   required adversarial tests).
//! - **An in-flight verification**, once `verify::verify_deploy`'s
//!   log-gated critical section has actually started running on a
//!   blocking-pool thread, is not interrupted by the signal being received —
//!   the guaranteed case above — and completes, writing its
//!   `Approved`/`Refused` marker durably, before this process actually
//!   exits. **The narrower gap this leaves**, named rather than silently
//!   assumed away: a `Response` still in `read_loop`'s async parsing, the
//!   rate-limit check, or the moment of dispatch into `spawn_blocking` —
//!   before `verify_deploy` has been entered at all — can be cancelled by a
//!   signal arriving in that window, with no `log.jsonl` trace of it ever
//!   having arrived. That window is on the order of a parsed JSON line and a
//!   function call, not an install; closing it would mean tracking
//!   outstanding request-handling separately from Tokio's own task
//!   lifecycle, which is more machinery than this round's scope asks for.
//! - **An install that has already written a binary** is deep enough inside
//!   the same `spawn_blocking` closure (`run_response`, `crate::card`,
//!   covering the whole verify -> mint -> consume -> install sequence) that
//!   the guaranteed case above applies unconditionally: writing any binary
//!   at all only happens well after `verify_deploy` has already run, so
//!   reaching that point proves the closure is running, and the same
//!   runtime-drop guarantee covers the rest of the closure end to end,
//!   including both final restarts. A signal received mid-install therefore
//!   neither leaves a binary half-written (the write+fsync+rename sequence
//!   `install::install_file_atomic` uses is what already makes a single
//!   *file's* replacement atomic; that is unrelated to and unaffected by
//!   process shutdown timing) nor truncates the plan partway for a reason
//!   this process introduced — a genuinely half-installed set from a
//!   *harder* kill (`SIGKILL`, power loss) is the pre-existing, documented,
//!   distinguishable trace `install.rs`'s own module doc already accounts
//!   for, not a new failure mode `main.rs` adds.
//!
//! This is a deliberate choice not to build a custom drain mechanism: Tokio's
//! own runtime-drop behavior already gives the right answer once a signal
//! lands inside a `spawn_blocking` closure, and closing the narrower
//! async-dispatch gap above is more machinery than this task's scope asks
//! for — named as a real, if small, limitation rather than rounded up to a
//! guarantee that was never actually true.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::{Parser, Subcommand};
use tokio::net::UnixListener;

use tunel_updated::admin;
use tunel_updated::card;
use tunel_updated::ceremony;
use tunel_updated::install;
use tunel_updated::stage;
use tunel_updated::store::Store;
use tunel_updated::watchdog;

/// See the module doc's "Socket ownership and modes" section.
const CARD_SOCKET_GROUP: &str = "tunneld";
/// See the module doc's "Socket ownership and modes" section.
const STAGE_SOCKET_GROUP: &str = "tunel-link";

#[derive(Parser)]
#[command(
    name = "tunel-updated",
    about = "root-owned, phone-approved software updater"
)]
struct Cli {
    /// The updater's own durable state directory. Real value:
    /// `/var/lib/tunel-updated`, 0700 root.
    #[arg(long, global = true, default_value = tunel_updated::store::DEFAULT_STORE_DIR)]
    store: PathBuf,
    /// `admin.sock` — see `crate::admin`'s module doc. `run` binds and
    /// serves it; `trust`/`list` try it first and fall back to opening the
    /// store directly only when nothing answers there at all.
    #[arg(long, global = true, default_value = "/run/tunel-updated/admin.sock")]
    admin_socket: PathBuf,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the daemon: bind all three sockets, run the startup sweeps,
    /// serve until a shutdown signal arrives.
    Run {
        #[arg(long, default_value = "/run/tunel-updated/card.sock")]
        card_socket: PathBuf,
        #[arg(long, default_value = "/run/tunel-updated/stage.sock")]
        stage_socket: PathBuf,
        /// Where the three server binaries are installed. See
        /// `tunel_updated::install::InstallTargets::bin_dir`.
        #[arg(long, default_value = "/usr/local/bin")]
        bin_dir: PathBuf,
        /// Where the PWA's static assets are installed. See
        /// `tunel_updated::install::InstallTargets::pwa_dir`.
        #[arg(long, default_value = "/etc/tunel/pwa")]
        pwa_dir: PathBuf,
        /// The non-root account whose user manager runs `tunel-cp`: it is
        /// restarted, and probed after a boot, as `systemctl --user -M
        /// <operator>@`.
        #[arg(long)]
        operator: String,
    },
    /// Promote a candidate deploy-signing key the phone submitted, by its
    /// fingerprint. Run this only after comparing the fingerprint printed
    /// here against the one on the phone's own screen — see `crate::
    /// ceremony`'s module doc for the property this comparison protects.
    /// Works whether or not the daemon is currently running — see
    /// `crate::admin`'s module doc for why that needed fixing.
    Trust { fingerprint: String },
    /// Remove a pinned deploy-signing key, by its full fingerprint as `list`
    /// prints it. Nothing it signs, a deploy or a root command, is trusted
    /// afterwards. Works whether or not the daemon is running.
    Untrust { fingerprint: String },
    /// Print the pinned signers, any candidates awaiting `trust`, the
    /// pending stage (if any), and the install log — for audit at the desk.
    /// Works whether or not the daemon is currently running; see `crate::
    /// admin`'s module doc.
    List,
}

fn main() -> anyhow::Result<()> {
    // Diagnostics to stderr, matching every other binary in this workspace:
    // stdout is reserved for what a subcommand prints for a human or a
    // script to read (`trust`'s confirmation, `list`'s audit dump).
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .init();
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Run {
            card_socket,
            stage_socket,
            bin_dir,
            pwa_dir,
            operator,
        } => {
            let operator = install::Operator::parse(&operator)?;
            // `trust`/`list` are one-shot commands with no need of an async
            // runtime at all; only `run` pays for one, and it is built here
            // rather than via `#[tokio::main]` so that choice is visible at
            // the call site instead of applying uniformly to every
            // subcommand. See the module doc's "Shutdown" section for why
            // this `Runtime` being dropped only after `run` returns is
            // load-bearing, not incidental.
            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(run(
                &cli.store,
                &card_socket,
                &stage_socket,
                &cli.admin_socket,
                bin_dir,
                pwa_dir,
                operator,
            ))
        }
        Cmd::Trust { fingerprint } => run_trust(&cli.store, &cli.admin_socket, &fingerprint),
        Cmd::Untrust { fingerprint } => run_untrust(&cli.store, &cli.admin_socket, &fingerprint),
        Cmd::List => run_list(&cli.store, &cli.admin_socket),
    }
}

/// `trust`'s whole implementation — see `crate::admin`'s module doc for why
/// this tries the running daemon first (`admin::try_request`) and only
/// opens the store directly when nothing answers at all.
fn run_trust(store_root: &Path, admin_socket: &Path, fingerprint: &str) -> anyhow::Result<()> {
    match admin::try_request(
        admin_socket,
        &admin::AdminRequest::Trust {
            fingerprint: fingerprint.to_string(),
        },
    ) {
        admin::AdminOutcome::Response(resp) if resp.ok => {
            println!("promoted candidate {fingerprint} to a pinned signer");
            Ok(())
        }
        admin::AdminOutcome::Response(resp) => {
            anyhow::bail!(resp
                .error
                .unwrap_or_else(|| "the daemon refused the request".to_string()))
        }
        admin::AdminOutcome::ConnectedButFailed(msg) => {
            // The daemon evidently IS running (we just spoke to it) --
            // falling back to a direct `Store::open` here would reintroduce
            // the exact hang this module exists to close. A legible
            // refusal instead.
            anyhow::bail!("the running daemon's admin socket did not answer correctly: {msg}")
        }
        admin::AdminOutcome::NotRunning => {
            let store = open_store_for_desk_command(store_root)?;
            ceremony::promote(&store, fingerprint)?;
            println!("promoted candidate {fingerprint} to a pinned signer");
            Ok(())
        }
    }
}

/// `list`'s whole implementation — see [`run_trust`]'s own comment for the
/// same daemon-first, direct-fallback shape.
/// `untrust`, through the running daemon's `admin.sock` when it answers,
/// otherwise against the store directly, exactly as [`run_trust`] does.
fn run_untrust(store_root: &Path, admin_socket: &Path, fingerprint: &str) -> anyhow::Result<()> {
    match admin::try_request(
        admin_socket,
        &admin::AdminRequest::Untrust {
            fingerprint: fingerprint.to_string(),
        },
    ) {
        admin::AdminOutcome::Response(resp) if resp.ok => {
            println!("removed pinned signer {fingerprint}");
            Ok(())
        }
        admin::AdminOutcome::Response(resp) => {
            anyhow::bail!(resp
                .error
                .unwrap_or_else(|| "the daemon refused the request".to_string()))
        }
        admin::AdminOutcome::ConnectedButFailed(msg) => {
            anyhow::bail!("the running daemon's admin socket did not answer correctly: {msg}")
        }
        admin::AdminOutcome::NotRunning => {
            let store = open_store_for_desk_command(store_root)?;
            store.untrust_signer(fingerprint)?;
            println!("removed pinned signer {fingerprint}");
            Ok(())
        }
    }
}

fn run_list(store_root: &Path, admin_socket: &Path) -> anyhow::Result<()> {
    match admin::try_request(admin_socket, &admin::AdminRequest::List) {
        admin::AdminOutcome::Response(resp) if resp.ok => {
            print!("{}", resp.text.unwrap_or_default());
            Ok(())
        }
        admin::AdminOutcome::Response(resp) => {
            anyhow::bail!(resp
                .error
                .unwrap_or_else(|| "the daemon refused the request".to_string()))
        }
        admin::AdminOutcome::ConnectedButFailed(msg) => {
            anyhow::bail!("the running daemon's admin socket did not answer correctly: {msg}")
        }
        admin::AdminOutcome::NotRunning => {
            let store = open_store_for_desk_command(store_root)?;
            print!("{}", admin::audit_text(&store));
            Ok(())
        }
    }
}

/// Opens the store for `run_trust`/`run_list`'s direct fallback path —
/// reached only when `admin::try_request` could not even connect
/// (`AdminOutcome::NotRunning`). **Never blocks.**
///
/// A connect failure is not proof the daemon is not running: `run`'s own
/// startup opens the store *before* binding `admin.sock` (sweeping stale
/// scratch state first), so a socket that does not exist yet, one replaced
/// by a stale file, or one whose permissions were changed all report the
/// identical connect failure whether or not something is actively holding
/// the lock this call is about to want. A blocking `Store::open` here
/// reproduces the exact hang the admin socket exists to close, just moved
/// one level down — reproduced directly against the built binary (an
/// unlinked socket, a plain file in its place, and a `chmod 000` socket all
/// hung indefinitely under the earlier, always-blocking version of this
/// call). `Store::try_open` never waits: `None` means something else holds
/// the lock right now, reported as a legible refusal instead.
fn open_store_for_desk_command(store_root: &Path) -> anyhow::Result<Store> {
    match Store::try_open(store_root)? {
        Some(store) => Ok(store),
        None => anyhow::bail!(
            "the store at {} is locked by another process (the daemon may be running, or \
             starting up); try again in a moment, or reach it through the running daemon's \
             own admin socket",
            store_root.display()
        ),
    }
}

/// Runs the daemon until a shutdown signal arrives. See the module doc for
/// the full startup order and the shutdown reasoning.
async fn run(
    store_root: &Path,
    card_socket: &Path,
    stage_socket: &Path,
    admin_socket: &Path,
    bin_dir: PathBuf,
    pwa_dir: PathBuf,
    operator: install::Operator,
) -> anyhow::Result<()> {
    // Never blocks: a second `tunel-updated run` started against the same
    // store used to hang silently, with no output, indistinguishable from a
    // process that was merely slow to start. `Store::try_open` reports the
    // conflict immediately instead.
    let store = match Store::try_open(store_root)? {
        Some(store) => store,
        None => anyhow::bail!(
            "another tunel-updated process already holds the lock on {} -- is it already \
             running?",
            store_root.display()
        ),
    };

    let swept_bundles =
        store.sweep_orphaned_bundles(tunel_updated::store::ORPHANED_BUNDLE_STALE_AGE);
    if swept_bundles > 0 {
        tracing::info!(
            count = swept_bundles,
            "startup: swept orphaned staged bundles"
        );
    }
    let swept_scratch = install::sweep_stale_install_scratch(install::SCRATCH_STALE_AGE);
    if swept_scratch > 0 {
        tracing::info!(
            count = swept_scratch,
            "startup: swept orphaned install scratch directories"
        );
    }

    let store = Arc::new(store);

    let card_listener = bind_narrowed(card_socket, Some(CARD_SOCKET_GROUP))?;
    let stage_listener = bind_narrowed(stage_socket, Some(STAGE_SOCKET_GROUP))?;
    // `admin.sock` is root-only: every caller of `trust`/`list` already has
    // to be root (via `prompt_pswd`) to reach this store's directory at
    // all, so there is no group to narrow to — see `crate::admin`'s module
    // doc.
    let admin_listener = bind_narrowed(admin_socket, None)?;

    // The one lock `card.sock`'s `run_response` and `stage.sock`'s
    // `handle_cancel`/`sweep_due` now genuinely share — see `crate::stage::
    // serve_stage_with_config_and_gate`'s doc comment for the corruption
    // window this closes. Constructed once, here, and handed to both.
    let cross_socket_gate = Arc::new(std::sync::Mutex::new(()));
    let admin_gate = Arc::clone(&cross_socket_gate);

    // The one root-request slot, handed to both servers below. Built after
    // the store and before either listener serves: if the root command's
    // unit is active now, the slot starts held and installs are refused
    // until a sweep sees it end.
    let root_slot = Arc::new(tunel_updated::root::RootSlot::new(
        Arc::clone(&store),
        Arc::new(tunel_updated::root::SystemdRootRunner::in_store(store_root)),
        tunel_updated::root::RootConfig::default(),
    ));

    let card_config = card::CardConfig {
        bin_dir,
        pwa_dir,
        ..card::CardConfig::new(operator)
    };

    // The watchdog's supervisor: recovery first (an install this daemon was
    // killed in the middle of, or one whose deadline passed while it was
    // down), then the deadline, every `SUPERVISOR_INTERVAL`, for the life of
    // the process. A thread of its own, never a task: a rollback blocks on
    // restarts for minutes, and it must run when nothing is connected at
    // all. It shares the store and the install gate with `card.sock`, so a
    // commit, a timeout and a restore never interleave.
    let supervisor =
        Arc::new(card_config.watchdog(Arc::clone(&store), Arc::clone(&cross_socket_gate)));
    std::thread::Builder::new()
        .name("watchdog".to_string())
        .spawn(move || supervisor.run_supervisor(watchdog::SUPERVISOR_INTERVAL))?;

    let card_task = tokio::spawn(card::serve_card_with_config_and_gate(
        Arc::clone(&store),
        card_listener,
        card_config,
        Arc::clone(&cross_socket_gate),
        Arc::clone(&root_slot),
    ));
    let stage_task = tokio::spawn(stage::serve_stage_with_config_and_gate(
        Arc::clone(&store),
        stage_listener,
        stage::StageConfig::default(),
        cross_socket_gate,
        root_slot,
    ));
    let admin_task = tokio::spawn(admin::serve_admin(
        Arc::clone(&store),
        admin_listener,
        admin_gate,
    ));

    tracing::info!(
        store = %store_root.display(),
        card_socket = %card_socket.display(),
        stage_socket = %stage_socket.display(),
        admin_socket = %admin_socket.display(),
        "tunel-updated: listening"
    );

    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    // Any server task returning at all (all three loop forever on success)
    // means something has gone wrong badly enough that this daemon can no
    // longer do its job — the phone's only path to a signed deploy, the
    // resident's only path to staging one, or the desk's only path to the
    // ceremony would each be silently gone. An earlier version of this
    // `select!` logged that case and then still fell through to `Ok(())`
    // regardless of which arm fired — so systemd
    // read a clean exit(0) and never restarted a daemon that had, in
    // effect, already stopped doing its job. Each server-exit arm below
    // returns `Err` instead, which `main` propagates as a non-zero exit.
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {
            tracing::info!("tunel-updated: received SIGINT; shutting down");
            Ok(())
        }
        _ = sigterm.recv() => {
            tracing::info!("tunel-updated: received SIGTERM; shutting down");
            Ok(())
        }
        result = card_task => {
            tracing::error!(?result, "tunel-updated: card.sock server exited unexpectedly");
            anyhow::bail!("card.sock server exited unexpectedly: {result:?}")
        }
        result = stage_task => {
            tracing::error!(?result, "tunel-updated: stage.sock server exited unexpectedly");
            anyhow::bail!("stage.sock server exited unexpectedly: {result:?}")
        }
        result = admin_task => {
            tracing::error!(?result, "tunel-updated: admin.sock server exited unexpectedly");
            anyhow::bail!("admin.sock server exited unexpectedly: {result:?}")
        }
    }

    // No forced abort of either server task or of any in-flight
    // `spawn_blocking` work on the clean-shutdown path — see the module
    // doc's "Shutdown" section for why simply returning here is the right
    // behaviour given how `main` drives this function's `Runtime`.
}

/// Binds a fresh `UnixListener` at `path` (removing a stale socket file left
/// by a previous run, if any) and narrows it to `0660`, group `group` — see
/// the module doc's "Socket ownership and modes" section.
fn bind_narrowed(path: &Path, group: Option<&str>) -> anyhow::Result<UnixListener> {
    if let Some(parent) = path.parent() {
        // `mode(0o755)` here, not a bare `create_dir_all`, and not merely
        // the umask guard below: a directory holding a socket governs who
        // may `unlink` and replace what sits at that path, independent of
        // the socket file's own mode. An unprivileged caller who can unlink
        // `admin.sock` and bind their own listener in its place can forge
        // the desk ceremony end to end (a locally run `trust` printed a
        // fabricated pinned-signers list and a fake promotion, exit 0,
        // while the real `signers/` stayed empty) -- confirmed live. What
        // actually closes that is the WRITE bit: this directory is
        // root-owned (the daemon runs as root, with no `User=` in its
        // unit), so `0o755` (owner rwx, group/other r-x) already denies
        // every non-root caller the write permission `unlink`+`bind`
        // requires, exactly as it did at `0o700` -- the two modes differ
        // only in whether a non-root caller may READ and TRAVERSE the
        // directory, not in whether one may write to it. That distinction
        // is required, not incidental: `card.sock` and `stage.sock` sit in
        // this same directory (this daemon's `RuntimeDirectory`, shared by
        // all three sockets), and `tunneld` (running as the `tunneld` user)
        // must traverse in to reach the first while the operator's own
        // account -- and therefore every resident, per this project's own
        // "a resident is not sandboxed from the operator" rule -- must
        // traverse in to reach the second. A `0o700` directory here would
        // deny both regardless of either socket's own 0660 mode, which is
        // the one thing the systemd unit's own `RuntimeDirectory=` default
        // (`0755`, deliberately left unset rather than overridden) already
        // gets right; this function used to fight that default every time
        // it ran, silently re-narrowing the directory back to `0700` on
        // every bind and leaving both channels dead with nothing pointing
        // at the cause. `admin.sock` needs no directory-level secrecy of
        // its own beyond the write-bit property above: its root-only-ness
        // already rests on its own `0600`, no-group file mode (see the
        // module doc's "Socket ownership and modes" section), which a
        // shared, more permissive parent does not weaken.
        //
        // `DirBuilder::mode(0o755)` alone is not enough: with
        // `recursive(true)` it has `create_dir_all` semantics, which return
        // `Ok` for a directory that already exists **without touching its
        // mode at all**. `/run` is tmpfs cleared at boot, not at
        // `systemctl restart` -- this daemon exists precisely so the
        // operator can deploy without rebooting -- so a directory left
        // narrower (or wider) by an earlier run, or by whatever created
        // `RuntimeDirectory` before this process's first bind, would
        // otherwise keep that mode straight through to the next reboot,
        // with nothing here noticing. The explicit `set_permissions` below
        // is what actually closes that: unconditional, every call, matching
        // the same "narrow it regardless of how it got here" posture
        // `narrow_socket_group` already takes for the socket file itself.
        use std::os::unix::fs::DirBuilderExt as _;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o755)
            .create(parent)?;
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o755))
                .map_err(|e| anyhow::anyhow!("could not narrow {}: {e}", parent.display()))?;
        }
    }
    // `symlink_metadata`, not `Path::exists`: `exists` follows a symlink
    // and reports `false` for a dangling one, which reads "cannot tell
    // what's here" as "nothing's here" -- the same trap
    // `crates/tunel-cp/src/browse.rs` and this crate's own `Store::
    // clear_pending` already learned to avoid. A dangling symlink left at
    // this exact path (only placeable while the parent directory was
    // writable -- the gap this function's own parent-mode fix above
    // closes) would otherwise survive this check unremoved, and `bind`
    // below would then fail with `EADDRINUSE` against a path that looks,
    // to `exists()`, like nothing was ever there.
    if std::fs::symlink_metadata(path).is_ok() {
        std::fs::remove_file(path)?;
    }
    let listener = bind_owner_only(path)?;
    narrow_socket_group(path, group);
    Ok(listener)
}

/// `UnixListener::bind`, with the process umask forced to `0o077` (owner-
/// only at creation) for the duration of the call, regardless of the
/// process's own ambient umask, restored immediately after whether the bind
/// succeeds or not. Factored out of [`bind_narrowed`] as its own function so
/// this specific guard is directly testable: `UnixListener::bind` alone
/// creates the socket file at `0777 & !umask` -- never a mode that means
/// anything about who else may connect -- and [`bind_narrowed`]'s own
/// narrowing chmod only runs *after* this returns, so a caller checking only
/// the *final* mode a full `bind_narrowed` call leaves behind cannot tell
/// this guard apart from its absence (the chmod produces the same end state
/// either way). Measured directly: under `umask 0000`, the socket briefly
/// existed at `0777`, world-writable, before that chmod narrowed it.
/// `deploy/tunel-updated.service`'s own `UMask=0077` closes the gap in
/// production, but that is the *unit file's* guarantee, not this
/// function's own -- and nothing here should depend on a caller having set
/// the right umask first, which is exactly why this function forces one of
/// its own rather than trusting the unit to have done so.
fn bind_owner_only(path: &Path) -> std::io::Result<UnixListener> {
    let previous_umask = unsafe { libc::umask(0o077) };
    let bound = UnixListener::bind(path);
    unsafe {
        libc::umask(previous_umask);
    }
    bound
}

/// Narrows `path` to `0660` and, if `group` names one, widens its group —
/// see [`bind_narrowed`] and the module doc's "Socket ownership and modes"
/// section. `group: None` (used for `admin.sock`, root-only by design) skips
/// the chown entirely and leaves the socket at `0600` — owner (root) only,
/// which `0o077`'s umask in [`bind_narrowed`] already produced; the
/// `set_permissions` call below still runs, for the same belt-and-suspenders
/// reason `install_file_atomic` elsewhere in this crate never trusts a mode
/// applied only "at creation."
///
/// Mirrors `crates/tunneld/src/app.rs::narrow_cp_socket_group`; reimplemented
/// locally rather than shared, per this crate's own
/// no-dependency-on-tunel-cp-or-tunneld rule (`crate::bundle`'s and
/// `crate::stage`'s module docs).
fn narrow_socket_group(path: &Path, group: Option<&str>) {
    use std::os::unix::fs::PermissionsExt as _;

    let mode = if group.is_some() { 0o660 } else { 0o600 };
    if let Err(e) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)) {
        tracing::warn!(
            path = %path.display(),
            error = %e,
            "failed to chmod socket; its intended peer may not be able to connect"
        );
        return;
    }

    let Some(group) = group else {
        return; // root-only by design (`admin.sock`) -- nothing more to do.
    };

    match lookup_group_gid(group) {
        Some(gid) => {
            // SAFETY: `path` was just bound and chmod'd above by this same
            // process; the only failure mode here is a permission/ownership
            // error from the kernel, reported via errno below.
            let rc = match cstring_path(path) {
                Some(c_path) => unsafe { libc::chown(c_path.as_ptr(), u32::MAX, gid) },
                None => -1,
            };
            if rc != 0 {
                let err = std::io::Error::last_os_error();
                // The group EXISTS, so this is an installed host that meant
                // to have this channel and does not: logged at `error`,
                // matching `narrow_cp_socket_group`'s own posture, since a
                // silent `warn` here would leave whichever peer this socket
                // was for crash-looping in a different journal with nothing
                // pointing at the cause.
                tracing::error!(
                    path = %path.display(),
                    group,
                    error = %err,
                    "could not set the socket's group; its intended peer will not be able to \
                     connect until this is fixed and the daemon restarted"
                );
            }
        }
        None => {
            tracing::warn!(
                group,
                path = %path.display(),
                "group not found; leaving socket group unchanged (expected on a development \
                 box — install.sh creates this group on a real install)"
            );
        }
    }
}

/// `None` on a path that isn't representable as a C string (contains a NUL
/// byte) — not expected in practice, but `CString::new` can fail and this
/// call site cannot propagate a `Result` without changing this purely
/// cosmetic step's own error path.
fn cstring_path(path: &Path) -> Option<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(path.as_os_str().as_bytes()).ok()
}

fn lookup_group_gid(name: &str) -> Option<libc::gid_t> {
    let c_name = std::ffi::CString::new(name).ok()?;
    // SAFETY: `getgrnam` returns either null or a pointer into libc's static
    // buffer; we only read fields out of it before any other libc call that
    // could reuse that buffer (this function makes none).
    let grp = unsafe { libc::getgrnam(c_name.as_ptr()) };
    if grp.is_null() {
        None
    } else {
        Some(unsafe { (*grp).gr_gid })
    }
}

// ------------------------------------------------------------------- tests
//
// **Why these live here rather than only being exercised through `tests/
// main_cli.rs`'s end-to-end run.** The socket permission mechanism itself —
// the mode `bind_narrowed`/`narrow_socket_group` actually leaves a socket
// at — had no test coverage anywhere in this
// crate: `tests/card.rs`'s "resident connecting to card.sock" test proves
// `verify_deploy`'s signature check still gates an install even from an
// unauthenticated connection, which is real defense-in-depth, but it is not
// a test of the permission mechanism itself, which is what a resident's own
// UID is actually kept out by in production. These functions are private to
// this binary, so an integration test under `tests/` cannot reach them at
// all — `main.rs`'s own `#[cfg(test)]` module (already compiled by `cargo
// test` as "unittests src/main.rs", previously empty) is the only place
// that can.
//
// A genuine "connect as a different, unprivileged UID and confirm the
// kernel refuses it" test needs real privilege separation this sandbox does
// not reliably provide (dropping to a second real user account from a test
// process). What is tested here instead, honestly scoped: the mode this
// process actually leaves the socket at (`0660` with a group, `0600`
// without), and that a missing group or a pre-existing stale file at the
// target path never panics or silently leaves the socket at a wider mode —
// the two failure shapes that would otherwise hand the channel to more than
// its intended peer.
#[cfg(test)]
mod tests {
    use super::*;

    /// Serializes every test in this module that calls [`bind_narrowed`]
    /// (which itself briefly mutates the *process* umask around its own
    /// bind call) or otherwise touches the ambient umask directly — umask
    /// is not a per-thread attribute, and `cargo test` runs test functions
    /// from this binary on separate threads by default, so two concurrent
    /// save-set-restore sequences could interleave and leave the ambient
    /// umask corrupted for whichever test observes it last.
    static UMASK_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Property: [`bind_narrowed`] always narrows the socket to `0660` when
    /// given a group, regardless of whether that group actually exists on
    /// this machine — the chmod is unconditional; only the chown is
    /// best-effort. Mutation: in `narrow_socket_group`, move the
    /// `set_permissions` call inside the `Some(gid) => { .. }` arm (i.e.
    /// only chmod when the group lookup also succeeds). Run: this test's
    /// group name (deliberately not a real one) means the mode stays at
    /// whatever `UnixListener::bind` produced under the process umask
    /// instead of `0660`, and the assertion fails.
    #[tokio::test]
    async fn bind_narrowed_chmods_to_0660_even_when_the_group_lookup_fails() {
        let _guard = UMASK_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.sock");
        let listener = bind_narrowed(
            &path,
            Some("a-group-that-almost-certainly-does-not-exist-xyz123"),
        )
        .expect("bind must still succeed");
        drop(listener);
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o660,
            "the socket must be narrowed to 0660 even when the group lookup fails"
        );
    }

    /// Property: with `group: None` (the `admin.sock` case), the socket
    /// ends up at `0600` — owner (root) only, never group-readable. This is
    /// the one property `admin.sock`'s whole authentication rests on: every
    /// caller of `trust`/`list` must already be root to reach it.
    ///
    /// Mutation: in [`bind_narrowed`], change `let mode = if group.is_some()
    /// { 0o660 } else { 0o600 };` to always use `0o660`. Run: this test's
    /// `assert_eq!(mode, 0o600, ..)` fails, since the socket would be left
    /// group-writable with no group ever set on it (worse than either
    /// intended mode).
    #[tokio::test]
    async fn bind_narrowed_with_no_group_leaves_the_socket_owner_only() {
        let _guard = UMASK_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("admin.sock");
        let listener = bind_narrowed(&path, None).expect("bind must succeed");
        drop(listener);
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o600,
            "a socket with no group must be left owner-only, never group-accessible"
        );
    }

    /// Property: a stale, non-socket file already sitting at the target path
    /// (left behind by a hard-killed previous run) does not prevent binding
    /// — `bind_narrowed` removes it first.
    #[tokio::test]
    async fn bind_narrowed_removes_a_stale_file_at_the_target_path_first() {
        let _guard = UMASK_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.sock");
        std::fs::write(&path, b"stale, not a socket").unwrap();
        let listener = bind_narrowed(&path, None);
        assert!(
            listener.is_ok(),
            "a stale non-socket file at the path must not prevent binding: {listener:?}"
        );
    }

    /// Property: a **dangling symlink** at the target path (not a plain
    /// stale file — the sibling test above already covers that) does not
    /// prevent binding either. `Path::exists` follows a symlink and
    /// reports `false` for a dangling one, which reads "cannot tell what's
    /// here" as "nothing's here" and would leave the dangling link in place
    /// for `bind` to collide with (`EADDRINUSE`) — `bind_narrowed` uses
    /// `symlink_metadata` instead, which sees the link itself regardless of
    /// whether its target exists.
    ///
    /// Mutation: revert `bind_narrowed`'s removal check from
    /// `std::fs::symlink_metadata(path).is_ok()` to `path.exists()`. Run:
    /// this test's dangling symlink is never removed, `UnixListener::bind`
    /// fails with `EADDRINUSE`, and the `listener.is_ok()` assertion fails.
    #[tokio::test]
    async fn bind_narrowed_removes_a_dangling_symlink_at_the_target_path_first() {
        let _guard = UMASK_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.sock");
        // A symlink to a target that does not exist -- `path.exists()`
        // reports `false` for this, exactly the "cannot tell" == "absent"
        // trap this function's own comment names.
        std::os::unix::fs::symlink(dir.path().join("nowhere"), &path).unwrap();
        assert!(
            !path.exists(),
            "sanity: exists() must report false for a dangling symlink"
        );

        let listener = bind_narrowed(&path, None);
        assert!(
            listener.is_ok(),
            "a dangling symlink at the path must not prevent binding: {listener:?}"
        );
    }

    /// Property: `bind_narrowed` creates a parent directory that does not
    /// yet exist (`/run/tunel-updated` on a fresh boot, in production) at
    /// `0755` -- root-owned, world-traversable, write-only for the owner --
    /// regardless of the process's ambient umask. The directory holding a
    /// socket governs who may unlink and replace it, independent of the
    /// socket file's own mode; a `0777` directory around a correctly-`0600`
    /// `admin.sock` is exactly what let an unprivileged caller unlink the
    /// real socket and bind their own in its place, forging the desk
    /// ceremony end to end (see this function's own doc comment). What this
    /// test pins is narrower than "owner-only": specifically that no WRITE
    /// bit ever reaches group or other, which is the property that actually
    /// stops the unlink-and-replace attack -- traversal (the `r-x` bits
    /// `0755` grants beyond `0700`) is required elsewhere, for
    /// `card.sock`/`stage.sock` in this same directory, and is not itself a
    /// weakening.
    ///
    /// Mutation: revert the parent-directory creation to a bare
    /// `std::fs::create_dir_all(parent)` with no explicit mode. Run: this
    /// test sets the process umask to `0000` before calling `bind_narrowed`
    /// on a path whose parent does not yet exist, and the created
    /// directory's mode comes back `0777` instead of `0755`, failing the
    /// assertion.
    #[tokio::test]
    async fn bind_narrowed_creates_a_new_parent_directory_with_no_group_or_other_write() {
        let _guard = UMASK_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        // A parent that does not exist yet, matching `/run/tunel-updated`
        // not existing on a fresh boot -- `bind_narrowed` must create it.
        let path = dir.path().join("fresh-parent").join("admin.sock");

        // SAFETY: `umask` takes and returns a plain integer; held under
        // `UMASK_TEST_LOCK` for the whole window, matching the reasoning
        // `crate::install`'s own equivalent tests give.
        let previous = unsafe { libc::umask(0o000) };
        let result = bind_narrowed(&path, None);
        unsafe {
            libc::umask(previous);
        }
        let listener = result.expect("bind must succeed");
        drop(listener);

        use std::os::unix::fs::PermissionsExt as _;
        let parent_mode = std::fs::metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            parent_mode, 0o755,
            "a freshly created parent directory must be 0755 (traversable, but with no \
             group/other write bit) even under umask 0000"
        );
    }

    /// Property: a parent directory that **already exists** at a wider mode
    /// (matching `/run/tunel-updated` surviving from an earlier run --
    /// `/run` is tmpfs cleared at boot, not at `systemctl restart`, so this
    /// is the realistic case, not the fresh-boot one the sibling test above
    /// covers) is narrowed to `0755` too, not left untouched. `DirBuilder::
    /// create` with `recursive(true)` has `create_dir_all` semantics: it
    /// returns `Ok` for a directory that already exists *without touching
    /// its mode at all*, so `mode(0o755)` alone protects only the creation
    /// path, never a pre-existing wider directory.
    ///
    /// Mutation: delete the explicit `std::fs::set_permissions(parent,
    /// ..0o755)` call from `bind_narrowed`, leaving only
    /// `DirBuilder::mode(0o755)`. Run: this test pre-creates the parent at
    /// `0777` before calling `bind_narrowed`, and the directory's mode
    /// comes back `0777` unchanged instead of `0755`, failing the
    /// assertion.
    #[tokio::test]
    async fn bind_narrowed_narrows_a_parent_directory_that_already_exists_wider() {
        let _guard = UMASK_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("pre-existing-parent");
        std::fs::create_dir(&parent).unwrap();
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o777)).unwrap();
        let path = parent.join("admin.sock");

        let listener = bind_narrowed(&path, None).expect("bind must succeed");
        drop(listener);

        let parent_mode = std::fs::metadata(&parent).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            parent_mode, 0o755,
            "a pre-existing parent directory must be narrowed to 0755, not left at its \
             original (wider) mode -- and specifically must lose the group/other write bit \
             0777 carries, not merely lose read/execute"
        );
    }

    /// Property: [`bind_owner_only`] leaves the socket file itself at
    /// `0600` (owner-only) *at the moment `bind` returns*, before any
    /// narrowing chmod ever runs and regardless of the process's ambient
    /// umask — distinct from (and not provable by) checking `bind_narrowed`'s
    /// own *final* mode, which the chmod sets explicitly either way. This is
    /// what actually closes the window a live measurement found: a
    /// permissive ambient umask left the socket briefly `0777` between
    /// `bind` and the chmod.
    ///
    /// Mutation: remove the `libc::umask(0o077)`/restore pair from
    /// `bind_owner_only`, leaving a bare `UnixListener::bind(path)`. Run:
    /// under this test's `umask 0000`, the socket comes back `0777` instead
    /// of `0600`, and the assertion fails.
    #[tokio::test]
    async fn bind_owner_only_leaves_the_socket_at_0600_before_any_chmod_runs() {
        let _guard = UMASK_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("raw-bind-test.sock");

        // SAFETY: see the sibling test above.
        let previous = unsafe { libc::umask(0o000) };
        let result = bind_owner_only(&path);
        unsafe {
            libc::umask(previous);
        }
        let listener = result.expect("bind must succeed");

        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        drop(listener);
        // A freshly bound Unix socket's default request is 0777 (like a
        // directory's, not a regular file's 0666), so `0777 & !0o077 ==
        // 0700` is what "the umask guard worked" looks like here -- no
        // group or other bits, which is what actually matters (and what
        // `narrow_socket_group`'s later chmod narrows further still, to
        // 0660 or 0600 depending on the caller).
        assert_eq!(
            mode & 0o077,
            0,
            "bind_owner_only must leave the socket with no group/other bits even under umask \
             0000, before any chmod ever runs (raw mode was {mode:o})"
        );
    }

    /// Property: [`narrow_socket_group`] never panics when the named group
    /// does not exist — a missing group is a development-box condition this
    /// function must tolerate (logging, not crashing), not a hard error.
    #[tokio::test]
    async fn narrow_socket_group_never_panics_when_the_group_is_missing() {
        let _guard = UMASK_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.sock");
        let _listener = UnixListener::bind(&path).unwrap();
        // Reaching the end of this function without panicking is the
        // property under test.
        narrow_socket_group(
            &path,
            Some("a-group-that-almost-certainly-does-not-exist-xyz123"),
        );
    }

    /// Property: [`lookup_group_gid`] returns `None`, not a panic or a
    /// garbage value, for a name that does not resolve to a real group.
    #[test]
    fn lookup_group_gid_returns_none_for_a_nonexistent_group() {
        assert_eq!(
            lookup_group_gid("a-group-that-almost-certainly-does-not-exist-xyz123"),
            None
        );
    }
}

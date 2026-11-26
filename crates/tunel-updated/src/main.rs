//! `tunel-updated`'s entry point: the daemon (`run`), the desk trust ceremony
//! (`trust`, `untrust`), and an audit listing (`list`). `crates/tunel-updated/src/lib.rs`
//! describes the daemon. This file binds the three sockets, runs the startup
//! sweeps, and decides what a shutdown signal does.
//!
//! ## Socket ownership and modes (read before changing any of them)
//!
//! Every socket is created owner-only ([`bind_owner_only`] sets the process
//! umask to `0o077` around the bind, see its doc comment) and then set to its
//! final mode and group, as `crates/tunneld/src/app.rs::narrow_cp_socket_group`
//! does for `cp.sock`. The code is duplicated rather than shared because
//! `tunel-updated` is root-owned and does not depend on `tunel-cp` or
//! `tunneld` (see `crate::bundle`'s and `crate::stage`'s module docs).
//!
//! - **`card.sock` is `0660 root:tunneld`**: the `tunneld` service user can
//!   connect, and no process running as the operator, residents included,
//!   can. This mode is `card.sock`'s only authentication (`crate::card`'s
//!   module doc says what still holds if it is misconfigured). Using
//!   `tunel-link` here instead of `tunneld` would give every resident the
//!   card channel.
//! - **`stage.sock` is `0660 root:tunel-link`**, the group the operator's
//!   account belongs to. Every resident runs as the operator, so every
//!   resident can connect. That is intended: residents build the software
//!   this daemon installs.
//! - **`admin.sock` is `0600`, root-owned, with no group.** `trust`, `untrust`
//!   and `list` send their request through it while the daemon runs instead
//!   of opening the store (see `crate::admin`'s module doc). Every caller
//!   must already be root (through `prompt_pswd`) to reach the store
//!   directory, so no group needs access.
//!
//! A failed chown on either group socket is not fatal. A development checkout
//! has neither group, and nothing there connects across a user boundary
//! (the same rule as `narrow_cp_socket_group`). On an installed host the
//! group exists, so a chown failure there is a broken install and is logged
//! at `error`.
//!
//! ## Startup order
//!
//! 1. Open the [`Store`]. A first run creates the on-disk layout. This is the
//!    only `Store::open` in the daemon's lifetime: `admin.sock` answers
//!    `trust`, `untrust` and `list` from the same open store instead of each
//!    opening its own (see `crate::admin`'s module doc). The store's module
//!    doc explains why only one process may hold the directory lock.
//! 2. Run two sweeps: [`Store::sweep_orphaned_bundles`] (a bundle that a hard
//!    kill or power loss left in `staged/` with no `.meta`) and
//!    [`install::sweep_stale_install_scratch`] (an extraction directory a
//!    crash left during an install). Both run once, before any socket is
//!    bound. [`stage::sweep_stale_scratch_files`] is not called here, because
//!    `stage::serve_stage_with_config_and_gate` already calls it at its own
//!    startup.
//! 3. Bind `card.sock`, `stage.sock` and `admin.sock`. No server's startup
//!    depends on another, but binding all three before serving any means a
//!    failure to bind one stops startup before any socket accepts
//!    connections.
//! 4. Construct one cross-socket gate (`Arc<std::sync::Mutex<()>>`) and pass
//!    it to both `card::serve_card_with_config_and_gate` and
//!    `stage::serve_stage_with_config_and_gate`. The latter's doc comment
//!    describes the corruption window a `cancel` racing `card.sock`'s
//!    `consume_pending` would otherwise open.
//! 5. Start the watchdog's supervisor on its own thread
//!    (`tunel_updated::watchdog::Watchdog::run_supervisor`). It settles any
//!    `watchdog.json` a previous run left, then enforces the commit deadline.
//! 6. Spawn the three servers as tasks and wait for a shutdown signal.
//!
//! ## Shutdown
//!
//! On `SIGINT` or `SIGTERM`, [`run`] returns. It does not abort the server
//! tasks or close the sockets itself (dropping the `UnixListener`s closes
//! them), and it does not cancel work already running in `spawn_blocking`.
//!
//! **The guarantee is narrower than "a signal during a `Response` is
//! safe".** A standalone probe measured the boundary instead of assuming it
//! from Tokio's documentation. Dropping a multi-thread `Runtime` blocks the
//! calling thread until every `spawn_blocking` closure already running
//! finishes. A spawned async task that has not yet reached its
//! `spawn_blocking` call when the runtime is dropped is cancelled at its next
//! await point and never makes the call, leaving no record.
//! `crates/tunel-updated/tests/card.rs::dropping_the_runtime_after_the_blocking_install_has_started_lets_it_finish`
//! tests the guaranteed case on `card::run_response`. It waits for
//! `verify_deploy`'s `Approved` log entry, which shows the blocking closure
//! has started, before dropping the runtime, and claims nothing about the
//! other case.
//!
//! What this means for three states the daemon can be in:
//!
//! - **A pending stage** is the on-disk state [`Store::record_stage`] writes,
//!   `staged/<id>.bundle` plus `staged/<id>.meta`. It needs no handling at
//!   shutdown and is still there after a restart.
//! - **A verification** whose log-gated critical section in
//!   `verify::verify_deploy` has started on a blocking-pool thread is not
//!   interrupted. It completes and writes its `Approved` or `Refused` entry
//!   before the process exits. The remaining gap: a `Response` still in
//!   `read_loop`'s parsing, the rate-limit check, or the dispatch into
//!   `spawn_blocking`, before `verify_deploy` is entered, can be cancelled by
//!   a signal, and `log.jsonl` then has no entry for it. That window spans
//!   parsing one JSON line and a function call, not an install. Closing it
//!   would need request tracking separate from Tokio's task lifecycle, which
//!   this daemon does not have.
//! - **An install that has written a binary** is inside the same
//!   `spawn_blocking` closure (`crate::card`'s `run_response`, covering
//!   verify, mint, consume and install). A binary is written only after
//!   `verify_deploy` has run, so the closure is running and the runtime-drop
//!   guarantee covers the rest of it, both restarts included. A signal
//!   during an install therefore neither leaves a file half-written
//!   (`install::install_file_atomic`'s write, fsync and rename make each
//!   file's replacement atomic regardless of shutdown) nor stops the plan
//!   partway. A mixed set of binaries from a harder kill (`SIGKILL`, power
//!   loss) is the case `install.rs`'s module doc already describes, not one
//!   this file adds.
//!
//! No custom drain mechanism is built: Tokio's runtime drop already completes
//! a closure that has started, and the remaining async dispatch gap above is
//! a small, stated limitation.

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
    // Diagnostics go to stderr, as in every other binary in this workspace.
    // Stdout carries what a subcommand prints for a person or a script
    // (`trust`'s confirmation, `list`'s audit text).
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
            // Only `run` needs an async runtime. It is built here rather than by
            // `#[tokio::main]`, so the one-shot subcommands do not get one. The module
            // doc's "Shutdown" section depends on this `Runtime` being dropped only
            // after `run` returns.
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

/// `trust`: sends the request to the running daemon (`admin::try_request`)
/// and opens the store directly only when nothing answers on `admin.sock`
/// (see `crate::admin`'s module doc).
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
            // The daemon is running, because it accepted the connection. Falling
            // back to opening the store here would block on the daemon's lock, the
            // hang `admin.sock` exists to avoid, so the command fails with a message.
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

/// `untrust`, through the running daemon's `admin.sock` when it answers,
/// otherwise against the store directly, as [`run_trust`] does.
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

/// Opens the store for the direct path of `run_trust`, `run_untrust` and
/// `run_list`, used only when `admin::try_request` could not connect
/// (`AdminOutcome::NotRunning`). **Never blocks.**
///
/// A failed connect does not prove the daemon is stopped. `run` opens the
/// store before it binds `admin.sock` (the startup sweeps run in between),
/// and a socket that does not exist yet, a stale file in its place, or a
/// socket with changed permissions all give the same connect failure whether
/// or not another process holds the store lock. A blocking `Store::open` here
/// hung indefinitely in all three cases, measured against the built binary
/// (an unlinked socket, a plain file in its place, and a `chmod 000`
/// socket). `Store::try_open` does not wait: `None` means another process
/// holds the lock now, and the command reports that.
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

/// Runs the daemon until a shutdown signal arrives. The module doc describes
/// the startup order and the shutdown behavior.
async fn run(
    store_root: &Path,
    card_socket: &Path,
    stage_socket: &Path,
    admin_socket: &Path,
    bin_dir: PathBuf,
    pwa_dir: PathBuf,
    operator: install::Operator,
) -> anyhow::Result<()> {
    // Does not block. A blocking open made a second `tunel-updated run`
    // against the same store hang without output, which looked like a slow
    // start. `Store::try_open` reports the conflict at once.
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
    // `admin.sock` is root-only: every caller of `trust`, `untrust` and `list`
    // must already be root (through `prompt_pswd`) to reach the store
    // directory, so no group is set (see `crate::admin`'s module doc).
    let admin_listener = bind_narrowed(admin_socket, None)?;

    // The one lock that `card.sock`'s `run_response` and `stage.sock`'s
    // `handle_cancel` and `sweep_due` share. Constructed once here and passed
    // to both. `crate::stage::serve_stage_with_config_and_gate`'s doc comment
    // describes the corruption window it closes.
    let cross_socket_gate = Arc::new(std::sync::Mutex::new(()));
    let admin_gate = Arc::clone(&cross_socket_gate);

    // The one root-request slot, passed to both servers below. It is built
    // after the store and before either listener serves: if the root
    // command's unit is active now, the slot starts held and installs are
    // refused until a sweep finds the unit stopped.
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

    // The watchdog's supervisor first recovers (an install this daemon was
    // killed during, or one whose deadline passed while it was down), then
    // checks the deadline every `SUPERVISOR_INTERVAL` for the life of the
    // process. It runs on its own thread, not as a task, because a rollback
    // blocks on restarts for minutes and must run while nothing is connected.
    // It shares the store and the install gate with `card.sock`, so a commit,
    // a timeout and a restore never interleave.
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
    // The three server tasks loop forever on success, so any of them
    // returning means the phone's path to a signed deploy, a resident's path
    // to staging one, or the desk's path to the ceremony has stopped. Each
    // server-exit arm returns `Err`, which `main` turns into a non-zero exit,
    // so systemd restarts the daemon. Returning `Ok(())` there gave a clean
    // exit 0, and systemd did not restart a daemon that had stopped serving.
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

    // The clean-shutdown path aborts no server task and no `spawn_blocking`
    // work (module doc, "Shutdown", says why returning is enough given how
    // `main` drops this function's `Runtime`).
}

/// Binds a new `UnixListener` at `path`, removing any file a previous run
/// left there, and sets it to `0660` with group `group`, or `0600` when
/// `group` is `None` (module doc, "Socket ownership and modes").
fn bind_narrowed(path: &Path, group: Option<&str>) -> anyhow::Result<UnixListener> {
    if let Some(parent) = path.parent() {
        // The parent directory's mode decides who can `unlink` the socket and
        // bind a replacement at the same path, whatever the socket file's own
        // mode. A caller who can unlink `admin.sock` and bind a listener in its
        // place can fake the whole desk ceremony. This was confirmed live: a
        // locally run `trust` printed a fabricated pinned-signers list and a fake
        // promotion with exit 0, while the real `signers/` stayed empty. The
        // write bit is what prevents it. The directory is root-owned (the daemon
        // runs as root, with no `User=` in its unit), so `0o755` denies every
        // non-root caller the write permission that `unlink` and `bind` need, as
        // `0o700` would. The two modes differ only in read and traverse
        // permission, and traverse is required: `card.sock` and `stage.sock` are
        // in this directory too (the unit's `RuntimeDirectory`, shared by all
        // three sockets). `tunneld`, as the `tunneld` user, must traverse it to
        // reach `card.sock`, and the operator's account, so every resident, must
        // traverse it to reach `stage.sock`. Residents share the operator account's
        // socket access.
        // A `0o700` directory denies both,
        // whatever the sockets' `0660` modes. The unit leaves
        // `RuntimeDirectoryMode=` unset so the default `0755` applies. When this
        // function set `0o700` on every bind, both channels stopped working with
        // no log pointing at the cause. `admin.sock` needs no directory
        // secrecy beyond the write bit that non-root callers lack. Its own
        // `0600`, no-group mode keeps it root-only.
        //
        // `DirBuilder::mode(0o755)` alone is not enough. With `recursive(true)`
        // it has `create_dir_all` semantics and returns `Ok` for an existing
        // directory without changing its mode. `/run` is a tmpfs cleared at boot,
        // not at `systemctl restart`, and this daemon lets the operator deploy
        // without rebooting, so a directory left at another mode by an earlier run,
        // or by whatever created `RuntimeDirectory` first, would keep that mode
        // until the next reboot. The `set_permissions` below runs on every call,
        // as `narrow_socket_group` does for the socket file.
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
    // `symlink_metadata`, not `Path::exists`: `exists` follows a symlink and
    // returns `false` for a dangling one, so a dangling link would count
    // as absent (`crates/tunel-cp/src/browse.rs` and `Store::clear_pending`
    // avoid the same mistake). A dangling symlink at this path (possible only
    // while the parent directory was writable, which the mode fix above
    // prevents) would then stay, and `bind` would fail with `EADDRINUSE` on a
    // path that `exists()` reports as empty.
    if std::fs::symlink_metadata(path).is_ok() {
        std::fs::remove_file(path)?;
    }
    let listener = bind_owner_only(path)?;
    narrow_socket_group(path, group);
    Ok(listener)
}

/// `UnixListener::bind` with the process umask set to `0o077` for the call,
/// whatever the ambient umask, and restored afterwards whether or not the
/// bind succeeds. `UnixListener::bind` alone creates the socket file at
/// `0777 & !umask`, and [`bind_narrowed`]'s chmod runs only after this
/// returns. Under `umask 0000` the socket was measured to exist briefly at
/// `0777`, world-writable, before that chmod. The function is separate from
/// [`bind_narrowed`] so a test can check the mode before the chmod: the final
/// mode is the same with or without this guard.
/// `deploy/tunel-updated.service`'s `UMask=0077` closes the window in
/// production, but this function does not rely on the unit's setting.
fn bind_owner_only(path: &Path) -> std::io::Result<UnixListener> {
    let previous_umask = unsafe { libc::umask(0o077) };
    let bound = UnixListener::bind(path);
    unsafe {
        libc::umask(previous_umask);
    }
    bound
}

/// Sets `path` to `0660` and, if `group` is given, changes its group to it
/// (see [`bind_narrowed`] and the module doc's "Socket ownership and modes").
/// With `group: None` (`admin.sock`, root-only) no chown runs and the mode is
/// `0600`, the mode [`bind_owner_only`]'s umask already produced. The
/// `set_permissions` call still runs, as `install_file_atomic` elsewhere in
/// this crate does not rely on a mode applied at creation.
///
/// The same logic as `crates/tunneld/src/app.rs::narrow_cp_socket_group`,
/// duplicated because this crate does not depend on `tunel-cp` or `tunneld`
/// (`crate::bundle`'s and `crate::stage`'s module docs).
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
            // SAFETY: `c_path` is a valid NUL-terminated C string that outlives the
            // call. `path` was bound and chmod'd above by this process, and the only
            // failure is a permission or ownership error from the kernel, read from
            // errno below.
            let rc = match cstring_path(path) {
                Some(c_path) => unsafe { libc::chown(c_path.as_ptr(), u32::MAX, gid) },
                None => -1,
            };
            if rc != 0 {
                let err = std::io::Error::last_os_error();
                // The group exists, so this is an installed host that should have this
                // channel and does not. It is logged at `error`, as
                // `narrow_cp_socket_group` does, because the peer this socket serves
                // would otherwise restart in a loop in another journal with nothing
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

/// Returns `None` for a path containing a NUL byte, which `CString::new`
/// rejects. Callers treat that as a failed chown instead of returning an
/// error.
fn cstring_path(path: &Path) -> Option<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(path.as_os_str().as_bytes()).ok()
}

fn lookup_group_gid(name: &str) -> Option<libc::gid_t> {
    let c_name = std::ffi::CString::new(name).ok()?;
    // SAFETY: `getgrnam` returns null or a pointer into libc's static buffer.
    // The field is read before any other libc call that could reuse that
    // buffer (this function makes none).
    let grp = unsafe { libc::getgrnam(c_name.as_ptr()) };
    if grp.is_null() {
        None
    } else {
        Some(unsafe { (*grp).gr_gid })
    }
}

// These tests check the mode `bind_narrowed` and `narrow_socket_group`
// leave a socket at, which is what keeps a resident's UID out of
// `card.sock` and `admin.sock` in production. `tests/card.rs`'s test of a
// resident connecting to `card.sock` shows that `verify_deploy`'s
// signature check still gates an install on an unauthenticated
// connection, but it does not test the socket modes. These functions are
// private to this binary, so only this `#[cfg(test)]` module can call
// them.
//
// A test that connects as a second, unprivileged UID and expects the
// kernel to refuse needs a second real user account, which the test
// environment does not reliably provide. These tests check the mode this
// process leaves the socket at (`0660` with a group, `0600` without), and
// that a missing group or a stale file at the path neither panics nor
// leaves the socket at a wider mode. Those are the two failures that would
// open the channel to more than its intended peer.
#[cfg(test)]
mod tests {
    use super::*;

    /// Serializes every test in this module that calls [`bind_narrowed`] (which
    /// changes the process umask around its bind) or changes the umask itself.
    /// The umask is per process, not per thread, and `cargo test` runs a
    /// binary's tests on separate threads, so two concurrent save, set and
    /// restore sequences could leave the wrong umask for whichever test reads it
    /// last.
    static UMASK_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Property: [`bind_narrowed`] sets the socket to `0660` when given a group,
    /// whether or not the group exists. The chmod always runs, and only the
    /// chown is best-effort. Mutation: in `narrow_socket_group`, move the
    /// `set_permissions` call inside the `Some(gid) => { .. }` arm, so the chmod
    /// runs only when the group lookup succeeds. Run: this test's group does not
    /// exist, so the mode stays at what `UnixListener::bind` produced under the
    /// process umask instead of `0660`, and the assertion fails.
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

    /// Property: with `group: None` (the `admin.sock` case) the socket ends at
    /// `0600`, owner (root) only. `admin.sock`'s authentication depends on this
    /// mode alone: every caller of `trust` and `list` must be root to reach it.
    ///
    /// Mutation: in [`narrow_socket_group`], change `let mode = if
    /// group.is_some() { 0o660 } else { 0o600 };` to always use `0o660`. Run:
    /// this test's `assert_eq!(mode, 0o600, ..)` fails, because the socket is
    /// left group-writable with no group set on it, worse than either intended
    /// mode.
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

    /// Property: a stale non-socket file at the target path (left by a
    /// hard-killed run) does not prevent binding, because `bind_narrowed`
    /// removes it first.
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

    /// Property: a **dangling symlink** at the target path does not prevent
    /// binding either. `Path::exists` follows a symlink and returns `false` for
    /// a dangling one, so a check based on it would leave the link in place and
    /// `bind` would fail with `EADDRINUSE`. `bind_narrowed` uses
    /// `symlink_metadata`, which reads the link itself whether or not its target
    /// exists.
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
        // `path.exists()` returns `false` for a symlink whose target does not
        // exist.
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

    /// Property: `bind_narrowed` creates a missing parent directory
    /// (`/run/tunel-updated` after a boot, in production) at `0755`: root-owned,
    /// traversable by all, writable only by the owner, under any umask. The
    /// parent directory's mode decides who can unlink and replace the socket,
    /// whatever the socket file's mode. A `0777` directory around a `0600`
    /// `admin.sock` let an unprivileged caller unlink the real socket, bind its
    /// own, and fake the desk ceremony (see the comment in `bind_narrowed`).
    /// The test checks that no write bit reaches group or other, which is what
    /// prevents that replacement. The extra `r-x` bits `0755` grants over `0700`
    /// are required for `card.sock` and `stage.sock` in the same directory.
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
        // The parent does not exist yet, as `/run/tunel-updated` after a boot.
        let path = dir.path().join("fresh-parent").join("admin.sock");

        // SAFETY: `umask` takes and returns a plain integer. `UMASK_TEST_LOCK` is
        // held for the whole window, as in `crate::install`'s equivalent tests.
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

    /// Property: a parent directory that already exists at a wider mode is also
    /// set to `0755`. This is the common production case: `/run` is a tmpfs
    /// cleared at boot, not at `systemctl restart`, so `/run/tunel-updated`
    /// remains from the earlier run. `DirBuilder::create` with `recursive(true)`
    /// has `create_dir_all` semantics and returns `Ok` for an existing directory
    /// without changing its mode, so `mode(0o755)` alone covers only a newly
    /// created directory.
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

    /// Property: [`bind_owner_only`] leaves the socket file with no group or
    /// other bits at the moment `bind` returns, before any chmod and under any
    /// umask. Checking `bind_narrowed`'s final mode cannot show this, because
    /// the chmod sets that mode either way. A measurement found the socket
    /// briefly at `0777` between `bind` and the chmod under a permissive umask.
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
        // A new Unix socket is requested at 0777 (as a directory is, not 0666 as
        // a regular file is), so the guard produces `0777 & !0o077 == 0700`: no
        // group or other bits, which is the property that matters.
        // `narrow_socket_group`'s later chmod sets 0660 or 0600.
        assert_eq!(
            mode & 0o077,
            0,
            "bind_owner_only must leave the socket with no group/other bits even under umask \
             0000, before any chmod ever runs (raw mode was {mode:o})"
        );
    }

    /// Property: [`narrow_socket_group`] logs and does not panic when the named
    /// group does not exist, as on a development machine.
    #[tokio::test]
    async fn narrow_socket_group_never_panics_when_the_group_is_missing() {
        let _guard = UMASK_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.sock");
        let _listener = UnixListener::bind(&path).unwrap();
        // The test passes if this call returns without panicking.
        narrow_socket_group(
            &path,
            Some("a-group-that-almost-certainly-does-not-exist-xyz123"),
        );
    }

    /// Property: [`lookup_group_gid`] returns `None` for a name that is not a
    /// real group.
    #[test]
    fn lookup_group_gid_returns_none_for_a_nonexistent_group() {
        assert_eq!(
            lookup_group_gid("a-group-that-almost-certainly-does-not-exist-xyz123"),
            None
        );
    }
}

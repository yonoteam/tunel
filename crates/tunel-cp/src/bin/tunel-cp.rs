//! The control plane's operator surface. Residents are launched here, never
//! from the phone: the phone watches, messages, interrupts, and stops.

use anyhow::Context as _;
use clap::{Parser, Subcommand};
use proto::harness::Harness;
use std::path::PathBuf;
use std::sync::Arc;
use tunel_cp::app::launch::{AppLauncher, ChildAppLauncher, SystemdAppLauncher};
use tunel_cp::daemon::{AppConfig, Cp, CpConfig, StopMode};
use tunel_cp::launcher::{ChildLauncher, ResidentLauncher, SystemdLauncher};

#[derive(Parser)]
#[command(name = "tunel-cp", about = "tunel control plane")]
struct Cli {
    #[arg(long, global = true, default_value = "/etc/tunel/cp.toml")]
    config: PathBuf,
    /// Run residents as plain child processes instead of systemd units.
    /// Intended for development on a machine without systemd.
    #[arg(long, global = true)]
    no_systemd: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Serve the tunnel link until it closes.
    Serve,
    /// Launch a resident in a project directory.
    Start {
        #[arg(long)]
        dir: PathBuf,
        /// Defaults to `<dir>/agents/mandate.md`: a resident's operating
        /// instructions live in its own directory, so it can be stopped,
        /// inspected and restarted from them.
        #[arg(long)]
        mandate: Option<PathBuf>,
        /// Which harness the resident becomes: `claude-code` or `codex`.
        /// A resident's harness is decided here and never again, so a start
        /// that names none gets the one this command has always started.
        #[arg(long, value_parser = parse_harness, default_value = Harness::default().as_str())]
        harness: Harness,
    },
    /// Stop a resident so you can take its session over in a terminal.
    Handoff { model_id: String },
    /// Hand a session back to the control plane.
    Resume { model_id: String },
    /// Follow a resident's trace on the server.
    Tail { model_id: String },
    /// Stop a resident.
    Stop {
        model_id: String,
        /// Bring the session back afterwards instead of leaving it stopped.
        /// The phone reaches this same mode through the `mode` field of a
        /// signed `stop` payload; it is exposed here too because the operator
        /// is just as trusted a caller as the phone is — nothing about
        /// `Cp::stop_resident` cares which one asked.
        #[arg(long)]
        interrupt: bool,
    },
    /// Print the sandbox interface version this build was written against.
    /// The staging script compares it with the installed `tunel-sandbox`.
    SandboxInterface,
    /// Refuse launches unless system tmpfiles protects their private backing.
    CheckPrivateTmp,
    /// Serve a static app's folder on loopback. What a static app's unit
    /// runs; not meant to be typed.
    ServeStatic {
        #[arg(long)]
        root: PathBuf,
        #[arg(long)]
        entry: String,
        #[arg(long)]
        port: u16,
        /// Answer the first page load with a page that empties the origin's
        /// storage and then reloads to the entry: the address was another
        /// folder's before this one.
        #[arg(long)]
        clear_site_data: bool,
    },
}

/// Reads a harness word an operator typed.
///
/// Goes through the same deserializer the wire uses rather than matching the
/// words a second time here, so the CLI, the registry and the app cannot drift
/// into two vocabularies for one thing, and a harness added later is a word
/// this command knows without being edited. An unknown word is refused, with
/// the word and the known ones named: a launch gives a process write authority
/// over a directory, so defaulting one would hand that directory to a harness
/// nobody asked for.
fn parse_harness(word: &str) -> Result<Harness, String> {
    serde_json::from_value(serde_json::Value::String(word.to_string()))
        .map_err(|err| err.to_string())
}

/// Reads the config for whichever subcommand is about to run.
///
/// Every subcommand comes through here — the daemon's `serve` and each
/// one-shot operator command alike — so the decode and its validation are one
/// thing that happens once, and there is no path into a `Cp` that skipped it.
fn load(path: &PathBuf) -> anyhow::Result<CpConfig> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("reading the config at {}", path.display()))?;
    for key in tunel_cp::daemon::unrecognised_config_keys(&text) {
        tracing::warn!(
            key = %key,
            config = %path.display(),
            "the config carries a key the control plane does not read; if it is a \
             misspelling of one that is, that setting is not in effect"
        );
    }
    CpConfig::from_toml_str(&text).with_context(|| format!("the config at {}", path.display()))
}

fn main() -> anyhow::Result<()> {
    // Diagnostics to stderr, never to stdout. `start` prints a model id and
    // `tail` prints a resident's records, both of which are read by scripts
    // and by the smoke tests — a log line on the same stream is data
    // corruption, and a resident this process spawns inherits the stream too,
    // so its own logging would land in the middle of them.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .init();
    let cli = Cli::parse();
    // Inside an app's unit, which needs no config and may not be able to
    // read one.
    if let Cmd::ServeStatic {
        root,
        entry,
        port,
        clear_site_data,
    } = &cli.cmd
    {
        return tunel_cp::app::static_server::serve(root, entry, *port, *clear_site_data);
    }
    if let Cmd::SandboxInterface = &cli.cmd {
        println!("{}", tunel_sandbox::policy::INTERFACE_VERSION);
        return Ok(());
    }
    if let Cmd::CheckPrivateTmp = &cli.cmd {
        return tunel_cp::sandbox_policy::check_host_private_tmp_protection()
            .map_err(anyhow::Error::new);
    }
    let cfg = load(&cli.config)?;
    let launcher: Arc<dyn ResidentLauncher> = if cli.no_systemd {
        // Built against the adapter socket, not bare: without systemd there
        // is no unit to ask who a connecting shim is, and `serve` and `start`
        // are separate processes here. The socket is what they share, so a
        // launch records the pid it started beside it for whichever process
        // is serving to check the connection against.
        Arc::new(ChildLauncher::for_socket(&cfg.adapter_socket))
    } else {
        Arc::new(SystemdLauncher::default())
    };
    // Apps run the same way residents do: units in the operator's manager, or
    // children recorded beside the store so a later process can find them.
    let app_launcher: Arc<dyn AppLauncher> = if cli.no_systemd {
        Arc::new(ChildAppLauncher::new(
            cfg.store_dir.join("app-children.json"),
        ))
    } else {
        Arc::new(SystemdAppLauncher::new())
    };
    let apps = AppConfig::new(app_launcher, proto::app::app_ports());
    if cli.no_systemd {
        tracing::warn!("unmanaged --no-systemd development mode: no shared resident safety boundary is established");
    }

    // `Cp::new` claims the singleton guard on the adapter socket and binds
    // it — the daemon's own construction, for `serve`, which is the one
    // process meant to own that socket for its whole life. Every other
    // subcommand here is a one-shot operator command that only reads and
    // writes the registry, drives the launcher, or (for `tail`) reads the
    // trace store, and has no need of that socket at all. Building a full
    // `Cp` for those would collide with a running daemon's guard the moment
    // one is up — refusing every one-shot command outright, right when the
    // daemon it is meant to operate on is actually there — so they take
    // `Cp::open` instead, which never claims or binds it. See `Cp::open`'s
    // doc comment for the full reasoning.
    match cli.cmd {
        Cmd::Serve => {
            let cp = Cp::new_with_apps(cfg, launcher, apps)?;
            cp.run()?;
        }
        Cmd::Start {
            dir,
            mandate,
            harness,
        } => {
            let cp = Cp::open_with_apps(cfg, launcher, apps)?;
            let mandate_path = mandate.unwrap_or_else(|| dir.join("agents/mandate.md"));
            let prompt = std::fs::read_to_string(&mandate_path).map_err(|e| {
                anyhow::anyhow!("reading the mandate {}: {e}", mandate_path.display())
            })?;
            let id = cp.start_resident_as(&dir, &mandate_path, Some(&prompt), harness)?;
            println!("{id}");
        }
        Cmd::Handoff { model_id } => {
            let cp = Cp::open_with_apps(cfg, launcher, apps)?;
            let line = cp.handoff(&model_id)?;
            println!("{model_id} handed off. Take it over with:\n\n    {line}\n");
            println!("Hand it back with: tunel-cp resume {model_id}");
        }
        Cmd::Resume { model_id } => {
            let cp = Cp::open_with_apps(cfg, launcher, apps)?;
            cp.resume(&model_id)?;
            println!("{model_id} resumed");
        }
        Cmd::Tail { model_id } => {
            let cp = Cp::open_with_apps(cfg, launcher, apps)?;
            cp.tail(&model_id)?;
        }
        Cmd::Stop {
            model_id,
            interrupt,
        } => {
            let cp = Cp::open_with_apps(cfg, launcher, apps)?;
            let mode = if interrupt {
                StopMode::Interrupt
            } else {
                StopMode::Stop
            };
            println!("{}", cp.stop_resident(&model_id, mode)?);
        }
        Cmd::ServeStatic { .. } | Cmd::SandboxInterface | Cmd::CheckPrivateTmp => {
            unreachable!("answered before the config is read")
        }
    }
    Ok(())
}

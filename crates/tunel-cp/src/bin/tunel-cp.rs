//! The control plane's command line: the daemon (`serve`) and the one-shot
//! commands an operator runs at the server.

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

/// Parses a harness word an operator typed.
///
/// It uses the deserializer the wire uses rather than a second word match, so
/// the CLI, the registry and the app share one vocabulary, and a harness added
/// later is accepted here without editing this function. An unknown word is
/// refused with the word and the known ones named. A launch gives a process
/// write authority over a directory, so a default would give that directory to
/// a harness the operator did not name.
fn parse_harness(word: &str) -> Result<Harness, String> {
    serde_json::from_value(serde_json::Value::String(word.to_string()))
        .map_err(|err| err.to_string())
}

/// Reads the config for the subcommand about to run.
///
/// Every subcommand that reads the config calls this function, the daemon's
/// `serve` and each one-shot operator command alike, so decoding and
/// validation happen in one place and no path constructs a `Cp` without them.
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
    // Diagnostics go to stderr, never stdout. The command `start` prints a model id and
    // `tail` prints a resident's records, and scripts and the smoke tests read
    // both. A log line on stdout would corrupt that data, and a resident this
    // process spawns inherits the stream, so its logging would be interleaved
    // with the data too.
    //
    // `RUST_LOG` narrows or widens the filter and defaults to `info`. The
    // ceiling of `fmt()` itself is opened so that `trace` can take effect.
    {
        use tracing_subscriber::layer::SubscriberExt;
        use tracing_subscriber::util::SubscriberInitExt;
        let targets =
            tunel_cp::logging::log_targets(std::env::var("RUST_LOG").ok().as_deref(), "info");
        tracing_subscriber::fmt()
            .with_writer(std::io::stderr)
            .with_max_level(tracing::Level::TRACE)
            .finish()
            .with(targets)
            .init();
    }
    let cli = Cli::parse();
    // The command `serve-static` runs inside an app's unit, which needs no config and may
    // not be able to read one.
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
        // Built against the adapter socket: without systemd there is no unit
        // to identify a connecting shim, and `serve` and `start` are separate
        // processes. Both know the socket path, so a launch records the pid it
        // started beside the socket, and the serving process checks each
        // connection against that pid.
        Arc::new(ChildLauncher::for_socket(&cfg.adapter_socket))
    } else {
        Arc::new(SystemdLauncher::default())
    };
    // Apps run the same way residents do: as units in the operator's manager,
    // or as children recorded beside the store so a later process can find
    // them.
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

    // The constructor `Cp::new` claims the singleton guard on the adapter socket and binds
    // it. Only `serve` uses it, because the daemon owns that socket for its
    // whole life. Every other subcommand is a one-shot operator command that
    // reads and writes the registry, drives the launcher, or (for `tail`)
    // reads the trace store, and never uses the socket. Constructing them with
    // `Cp::new` would fail on a running daemon's guard, refusing every one-shot
    // command exactly when the daemon it operates on is running. They use
    // `Cp::open`, which never claims or binds the socket. The doc comment on `Cp::open`
    // gives the full reasoning.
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

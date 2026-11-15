use std::path::PathBuf;

fn default_claude_bin() -> String {
    "claude".to_string()
}

fn default_codex_bin() -> String {
    "codex".to_string()
}

fn default_heartbeat_ms() -> u64 {
    5_000
}

// The ceilings a resident is launched under, defaulted from one place so a
// config that names none and a `LaunchSpec` built in code cannot disagree
// about what a resident is allowed to take.
fn default_memory_max() -> String {
    crate::launcher::ResidentLimits::default().memory_max
}

fn default_tasks_max() -> u32 {
    crate::launcher::ResidentLimits::default().tasks_max
}

fn default_cpu_weight() -> u32 {
    crate::launcher::ResidentLimits::default().cpu_weight
}

fn default_trace_cap_bytes() -> u64 {
    crate::store::DEFAULT_TRACE_CAP_BYTES
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct CpConfig {
    pub registry_path: PathBuf,
    pub store_dir: PathBuf,
    pub adapter_socket: PathBuf,
    pub tunnel_socket: PathBuf,
    pub resident_bin: PathBuf,
    /// The harness a resident becomes. Defaults to the bare name, which the
    /// installer rewrites to an absolute path: a systemd user unit's `PATH`
    /// does not resolve it, and the launch succeeds regardless, so a bare name
    /// left in place is a resident that dies on arrival.
    #[serde(default = "default_claude_bin")]
    pub claude_bin: String,
    /// The Codex binary, chosen the same way and for the same reason. Note
    /// `install.sh` rewrites `claude_bin` to an absolute path and leaves this
    /// one alone, so a deployment that means to launch Codex residents has to
    /// name an absolute path here itself.
    #[serde(default = "default_codex_bin")]
    pub codex_bin: String,
    #[serde(default)]
    pub allowed_tools: Option<String>,
    #[serde(default = "default_heartbeat_ms")]
    pub heartbeat_ms: u64,
    /// The most bytes one channel's trace file may hold on disk, `control`
    /// included. Past it the store drops the oldest records — see
    /// [`crate::store::DEFAULT_TRACE_CAP_BYTES`] for what the number is worth
    /// and why. Nothing happens to the resident: the trace is bounded, the
    /// conversation is not, and the phone is told what is no longer there by
    /// the gap marker it already draws for an eviction.
    #[serde(default = "default_trace_cap_bytes")]
    pub trace_cap_bytes: u64,
    /// The optional directory tree that gates both device browse and launch.
    #[serde(default)]
    pub browse_root: Option<PathBuf>,
    /// `preview.sock`, where a file to be previewed is handed to `tunneld` as
    /// an open descriptor.
    ///
    /// An **override**, not a requirement. A file that names no value is
    /// given the sibling of its own `tunnel_socket` by
    /// [`proto::preview::default_socket_beside`] — the same derivation
    /// `tunneld` applies to the same path under its own name — which is what
    /// lets a deploy that can carry no configuration file still turn the
    /// preview on. The field stays an `Option` because `None` is still
    /// meaningful to a `CpConfig` built in code rather than read from a
    /// file: nothing can be previewed, and a device that asks is answered by
    /// the operator's log rather than by a mint.
    ///
    /// It is the control plane that opens the file, because `tunneld` runs as
    /// its own system user under `ProtectHome=true` and cannot see a
    /// resident's working directory at all.
    #[serde(default)]
    pub preview_socket: Option<PathBuf>,
    /// A resident's memory wall, in systemd's own vocabulary (`8G`, `512M`),
    /// because it is handed to the unit unaltered. There is no soft ceiling
    /// below it: `launcher::ResidentLimits` says why, with the measurement.
    ///
    /// Generous, and that is the decision rather than an accident: the sizing
    /// case is a release build and a large package install. A ceiling an
    /// ordinary day's work trips reads to the operator as a broken machine,
    /// and the thing these exist to protect — the control plane holding the
    /// kill switch — is protected by the OOM score inversion and by
    /// `MemoryLow` on the control plane's own unit, not by how tight these are.
    #[serde(default = "default_memory_max")]
    pub memory_max: String,
    #[serde(default = "default_tasks_max")]
    pub tasks_max: u32,
    /// A share of the processor, not a cap. `tunel-cp` is a sibling in the
    /// same slice, so this decides who runs when the machine is busy.
    #[serde(default = "default_cpu_weight")]
    pub cpu_weight: u32,
}

impl CpConfig {
    /// The ceilings, as the launcher takes them.
    pub fn resident_limits(&self) -> crate::launcher::ResidentLimits {
        crate::launcher::ResidentLimits {
            memory_max: self.memory_max.clone(),
            tasks_max: self.tasks_max,
            cpu_weight: self.cpu_weight,
        }
    }
}

/// The shortest heartbeat interval a config file may ask for.
pub const HEARTBEAT_MIN_MS: u64 = 100;

/// The longest heartbeat interval a config file may ask for.
pub const HEARTBEAT_MAX_MS: u64 = 6_000;

/// Every key `CpConfig` reads. Used to tell an operator that a key in the file
/// is not one of these, which is nearly always a misspelling of one that is.
const CONFIG_KEYS: [&str; 14] = [
    "registry_path",
    "store_dir",
    "adapter_socket",
    "tunnel_socket",
    "resident_bin",
    "claude_bin",
    "codex_bin",
    "allowed_tools",
    "heartbeat_ms",
    "browse_root",
    "preview_socket",
    "memory_max",
    "tasks_max",
    "cpu_weight",
];

/// Top-level keys in a config file that `CpConfig` does not read.
///
/// Reported rather than refused. The one file this matters for lives on a
/// deployed server, is root-owned, and cannot be inspected from a development
/// checkout — so a refusal here would be a control plane that will not start
/// over a key nobody can see. What it buys is the failure it names: a
/// misspelled `browse_root` leaves the key absent, and an absent `browse_root`
/// turns browsing and launching from a phone off rather than failing.
pub fn unrecognised_config_keys(text: &str) -> Vec<String> {
    let Ok(table) = toml::from_str::<toml::Table>(text) else {
        return Vec::new();
    };
    table
        .keys()
        .filter(|k| !CONFIG_KEYS.contains(&k.as_str()))
        .cloned()
        .collect()
}

impl CpConfig {
    /// Reads and validates a control plane config from the text of a TOML file.
    ///
    /// One decode, so a field is either the type it is declared as or the file
    /// is refused by name. The decode this replaced asked each field only
    /// whether it was present and a string, and answered a wrong type with the
    /// same silence as an absent one — which turned a mistyped `browse_root`
    /// into a deployment with no browsable root, a mistyped `claude_bin` into
    /// the bare name, and a negative `heartbeat_ms` into a `u64` wrap of some
    /// six hundred million years.
    ///
    /// Every fault is collected before any is reported. An operator reading
    /// this over a phone link does not get to iterate a restart at a time.
    pub fn from_toml_str(text: &str) -> anyhow::Result<Self> {
        let mut cfg: CpConfig = toml::from_str(text)?;
        // Filled here rather than by a `#[serde(default)]` function, which
        // cannot see a sibling field: the value depends on `tunnel_socket`,
        // which is the point of it. The placement relative to `faults()` is
        // free — nothing in `faults()` reads `preview_socket`, and a relative
        // `tunnel_socket` is refused on its own line either way.
        if cfg.preview_socket.is_none() {
            cfg.preview_socket = Some(proto::preview::default_socket_beside(&cfg.tunnel_socket));
        }
        let faults = cfg.faults();
        if faults.is_empty() {
            return Ok(cfg);
        }
        Err(anyhow::anyhow!(
            "the control plane config is not usable:\n{}",
            faults
                .iter()
                .map(|f| format!("  - {f}"))
                .collect::<Vec<_>>()
                .join("\n")
        ))
    }

    /// Everything wrong with an otherwise well-typed config, in one list.
    fn faults(&self) -> Vec<String> {
        let mut faults = Vec::new();

        // Every path here is resolved against the reader's working directory,
        // and this file has two readers running from different ones: the
        // daemon as a systemd user unit, and the operator's one-shot commands
        // from wherever a terminal happens to be. A relative path therefore
        // names two different files while both processes believe they share
        // one registry, one store and one socket.
        //
        // Canonical is not required, and cannot be: four of these name things
        // that do not exist until something creates them — the registry file,
        // the trace directory, and the two sockets, one of which `tunneld`
        // binds. Absolute is the part that is answerable while the file is
        // being read.
        for (name, path) in [
            ("registry_path", &self.registry_path),
            ("store_dir", &self.store_dir),
            ("adapter_socket", &self.adapter_socket),
            ("tunnel_socket", &self.tunnel_socket),
            ("resident_bin", &self.resident_bin),
        ] {
            if !path.is_absolute() {
                faults.push(format!(
                    "{name} = {:?} is relative; the daemon and the operator's own \
                     commands read this file from different working directories, so \
                     it must be an absolute path",
                    path.display().to_string()
                ));
            }
        }
        if let Some(root) = &self.browse_root {
            if !root.is_absolute() {
                faults.push(format!(
                    "browse_root = {:?} is relative; the one tree a phone may browse \
                     and launch into must be an absolute path",
                    root.display().to_string()
                ));
            }
        }
        if self.claude_bin.trim().is_empty() {
            faults.push(
                "claude_bin is empty; it names the harness binary a resident becomes".to_string(),
            );
        }
        if self.codex_bin.trim().is_empty() {
            faults.push(
                "codex_bin is empty; it names the harness binary a Codex resident becomes"
                    .to_string(),
            );
        }

        // The heartbeat is the phone's only evidence that the kill switch is
        // reachable, and it is wrong in both directions.
        //
        // Zero is the sharp one: `beat` publishes a heartbeat frame before it
        // parks, and every published frame is appended to the store, so a zero
        // interval stores frames as fast as the thread can run — in a channel
        // nothing rotates. Anything below the floor is the same failure more
        // slowly, buying evidence faster than a phone can act on it.
        //
        // The ceiling is measured from the client: it declares the kill switch
        // possibly down after eight seconds without a beat. An interval at or
        // beyond that is a warning showing more often than not, about the one
        // thing that must not be reported wrongly. The margin below eight
        // seconds is for link latency and for a beat that waited on a busy
        // registry.
        if !(HEARTBEAT_MIN_MS..=HEARTBEAT_MAX_MS).contains(&self.heartbeat_ms) {
            faults.push(format!(
                "heartbeat_ms = {} is outside {HEARTBEAT_MIN_MS}..={HEARTBEAT_MAX_MS}; \
                 below that every beat is a stored frame buying no evidence a phone can \
                 use, and above it the phone reports the kill switch may be down between \
                 beats",
                self.heartbeat_ms
            ));
        }
        faults
    }
}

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

// The resident ceilings default to `ResidentLimits::default()`, so a config
// that names none and a `LaunchSpec` built in code get the same limits.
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
#[cfg_attr(test, derive(serde::Serialize))]
pub struct CpConfig {
    pub registry_path: PathBuf,
    pub store_dir: PathBuf,
    pub adapter_socket: PathBuf,
    pub tunnel_socket: PathBuf,
    pub resident_bin: PathBuf,
    /// The harness binary a resident runs. Defaults to the bare name, which
    /// the installer rewrites to an absolute path. A systemd user unit's `PATH`
    /// does not resolve the bare name, yet the launch still reports success,
    /// so a resident launched with it exits immediately.
    #[serde(default = "default_claude_bin")]
    pub claude_bin: String,
    /// The Codex binary, with the same default and the same `PATH` problem.
    /// `install.sh` rewrites `claude_bin` to an absolute path but not this
    /// one, so a deployment that launches Codex residents must set an
    /// absolute path here.
    #[serde(default = "default_codex_bin")]
    pub codex_bin: String,
    #[serde(default)]
    pub allowed_tools: Option<String>,
    #[serde(default = "default_heartbeat_ms")]
    pub heartbeat_ms: u64,
    /// The most bytes one channel's trace file may hold on disk, `control`
    /// included. Past it the store drops the oldest records (see
    /// [`crate::store::DEFAULT_TRACE_CAP_BYTES`] for how the default was
    /// chosen). The resident is unaffected: only the trace is bounded, and the
    /// oldest history the phone can reach moves up to what the store keeps.
    #[serde(default = "default_trace_cap_bytes")]
    pub trace_cap_bytes: u64,
    /// The optional directory tree that gates both device browse and launch.
    #[serde(default)]
    pub browse_root: Option<PathBuf>,
    /// `preview.sock`, where a file to be previewed is passed to `tunneld` as
    /// an open descriptor.
    ///
    /// An **override**, not a requirement. A config file that names no value
    /// gets the sibling of its `tunnel_socket` from
    /// [`proto::preview::default_socket_beside`], the same derivation
    /// `tunneld` applies to the same path under its own key name. That lets a
    /// deploy, which cannot carry a configuration file, enable the preview.
    /// The field stays an `Option` because `None` is still meaningful for a
    /// `CpConfig` built in code: nothing can be previewed, and a device's
    /// request is refused with the reason written to the operator's log
    /// instead of a capability being minted.
    ///
    /// The control plane opens the file because `tunneld` runs as its own
    /// system user under `ProtectHome=true` and cannot read a resident's
    /// working directory.
    #[serde(default)]
    pub preview_socket: Option<PathBuf>,
    /// A resident's hard memory limit in systemd's syntax (`8G`, `512M`),
    /// because it is passed to the unit unaltered. There is no soft limit
    /// below it, and `launcher::ResidentLimits` gives the measurement behind
    /// that.
    ///
    /// Generous by decision: it is sized for a release build and a large
    /// package install. A limit that ordinary work reaches looks to the
    /// operator like a broken machine. The control plane, which holds the
    /// kill switch, is protected by the inverted OOM scores and by `MemoryLow`
    /// on its own unit, not by tight resident limits.
    #[serde(default = "default_memory_max")]
    pub memory_max: String,
    #[serde(default = "default_tasks_max")]
    pub tasks_max: u32,
    /// A relative CPU share, not a cap. `tunel-cp` is a sibling in the same
    /// slice, so this weight sets how CPU time is divided between them when
    /// the machine is busy.
    #[serde(default = "default_cpu_weight")]
    pub cpu_weight: u32,
}

impl CpConfig {
    pub fn resident_limits(&self) -> crate::launcher::ResidentLimits {
        crate::launcher::ResidentLimits {
            memory_max: self.memory_max.clone(),
            tasks_max: self.tasks_max,
            cpu_weight: self.cpu_weight,
        }
    }
}

pub const HEARTBEAT_MIN_MS: u64 = 100;

pub const HEARTBEAT_MAX_MS: u64 = 6_000;

/// Every key `CpConfig` reads. A key in the file outside this list is
/// reported to the operator, since it is nearly always a misspelling.
const CONFIG_KEYS: [&str; 15] = [
    "registry_path",
    "store_dir",
    "adapter_socket",
    "tunnel_socket",
    "resident_bin",
    "claude_bin",
    "codex_bin",
    "allowed_tools",
    "heartbeat_ms",
    "trace_cap_bytes",
    "browse_root",
    "preview_socket",
    "memory_max",
    "tasks_max",
    "cpu_weight",
];

/// Reported rather than refused. The deployed config file is root-owned and
/// cannot be inspected from a development checkout, so refusing would leave
/// the control plane unable to start over a key nobody can easily inspect.
/// The report catches one silent failure: a misspelled `browse_root` leaves
/// the key absent, and an absent `browse_root` disables browsing and
/// launching from a phone without any error.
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
    /// One typed decode, so a field of the wrong type refuses the file with
    /// the field's name. Treating a wrong type like an absent field would turn
    /// a mistyped `browse_root` into a deployment with no browsable root, a
    /// mistyped `claude_bin` into the bare name, and a negative `heartbeat_ms`
    /// into a `u64` wrap of some six hundred million years.
    ///
    /// Every fault is collected before any is reported, so an operator working
    /// over a phone link fixes them all after one failed restart.
    pub fn from_toml_str(text: &str) -> anyhow::Result<Self> {
        let mut cfg: CpConfig = toml::from_str(text)?;
        // Filled here rather than by a `#[serde(default)]` function, which
        // cannot read a sibling field, and the value is derived from
        // `tunnel_socket`. It may run before or after `faults()`, which does
        // not read `preview_socket` and refuses a relative `tunnel_socket` on
        // its own line in either case.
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

    fn faults(&self) -> Vec<String> {
        let mut faults = Vec::new();

        // A relative path resolves against the reader's working directory,
        // and this file has two readers with different ones: the daemon as a
        // systemd user unit, and the operator's one-shot commands from any
        // terminal. A relative path would therefore name two different files
        // while both processes assume one registry, one store and one socket.
        //
        // Canonical paths are not required and cannot be: four of these name
        // things that do not exist until created (the registry file, the trace
        // directory, and the two sockets, one of which `tunneld` binds). Only
        // absoluteness can be checked while the file is read.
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
        // reachable, and both too short and too long an interval break it.
        //
        // Zero is the worst case: `beat` publishes a heartbeat frame before it
        // parks, and every published frame is appended to the store, so a zero
        // interval appends frames to the `control` trace as fast as the thread
        // runs, and once that file reaches its byte cap each beat evicts older
        // `control` records. Any interval below the floor causes the same
        // failure more slowly, producing beats faster than a phone can act on
        // them.
        //
        // The ceiling comes from the client, which reports the kill switch as
        // possibly down after eight seconds without a beat. An interval at or
        // above that would show the warning most of the time, about the one
        // state that must never be misreported. The margin below eight seconds
        // covers link latency and a beat delayed by a busy registry.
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

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("../../../../deploy/cp.toml.example");

    const REQUIRED_ONLY: &str = r#"
registry_path = "/r"
store_dir = "/s"
adapter_socket = "/a"
tunnel_socket = "/t"
resident_bin = "/b"
"#;

    /// The example config is how an operator finds the settings, so a key the
    /// control plane reads and the example omits is a setting nobody can
    /// discover. Each key appears set or commented out at the start of a line.
    #[test]
    fn the_example_config_names_every_key_the_config_reads() {
        let missing: Vec<&str> = CONFIG_KEYS
            .into_iter()
            .filter(|key| {
                !EXAMPLE.lines().any(|line| {
                    let line = line.strip_prefix("# ").unwrap_or(line);
                    line.starts_with(&format!("{key} = "))
                })
            })
            .collect();
        assert!(
            missing.is_empty(),
            "deploy/cp.toml.example lacks {missing:?}: add each with its default, \
             commented out if the installer does not set it"
        );
    }

    /// A commented-out key with a default documents that default. Uncommenting
    /// it must change nothing, or the example states a default the code does
    /// not have.
    #[test]
    fn the_example_configs_commented_defaults_are_the_codes_defaults() {
        let defaults =
            serde_json::to_value(CpConfig::from_toml_str(REQUIRED_ONLY).unwrap()).unwrap();
        for key in ["trace_cap_bytes", "memory_max", "tasks_max", "cpu_weight"] {
            let prefix = format!("# {key} = ");
            let line = EXAMPLE
                .lines()
                .find(|line| line.starts_with(&prefix))
                .unwrap_or_else(|| panic!("deploy/cp.toml.example has no `{prefix}` line"));
            let text = format!("{REQUIRED_ONLY}{}\n", &line[2..]);
            let set = serde_json::to_value(CpConfig::from_toml_str(&text).unwrap()).unwrap();
            assert_eq!(
                set,
                defaults,
                "deploy/cp.toml.example documents `{}`, which is not the default in config.rs",
                &line[2..]
            );
        }
    }

    #[test]
    fn the_key_list_names_every_field_the_config_reads() {
        let cfg = CpConfig::from_toml_str(
            r#"
registry_path = "/r"
store_dir = "/s"
adapter_socket = "/a"
tunnel_socket = "/t"
resident_bin = "/b"
"#,
        )
        .unwrap();
        let value = serde_json::to_value(&cfg).unwrap();
        let mut fields: Vec<&str> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        fields.sort_unstable();
        let mut listed = CONFIG_KEYS;
        listed.sort_unstable();
        assert_eq!(fields, listed);
    }
}

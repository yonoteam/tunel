//! The models Codex offers a launch, asked of Codex itself.
//!
//! Codex lists its models on `model/list`, the same answer the in-session
//! model sheet reads (`bin/harness/codex/session.rs`, `note_model_list`). No
//! session exists yet at launch, so the control plane starts Codex to ask, in
//! exactly the way the weekly-limits check does (`usage.rs`): the same lean
//! argv with every configured MCP server turned off by name and no fallback to
//! a full start, a fresh empty folder under the same `usage-probe/` parent,
//! the same deadline, the whole process group killed, and one start in flight
//! behind a cache (`harness_probe`).

use std::path::Path;

use serde_json::Value;

use crate::harness_probe::{converse, in_fresh_folder, once_cached, prepare_parent, send, Flight};
use crate::usage::{codex_initialize, UsageProbeConfig};

/// The folder tag a model-list start runs under, inside `usage-probe/`.
const FOLDER_TAG: &str = "codex-models";

/// What Codex offered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexModels {
    /// The visible models' ids, in the order Codex listed them.
    pub ids: Vec<String>,
    /// Whether Codex answered with a list at all. `false` with no ids means
    /// it was not asked or gave no readable answer, which is not the same
    /// claim as offering nothing.
    pub read: bool,
}

impl CodexModels {
    fn unread() -> Self {
        Self {
            ids: Vec::new(),
            read: false,
        }
    }
}

/// The offer in a `model/list` reply — the whole JSON-RPC line — or `None`
/// when it carries no list.
///
/// A row marked `hidden` is left out, and the row's `id` is what is offered:
/// `id` is the string `turn/start` takes as `model`, while `displayName` is
/// prose. Codex's order is kept.
pub fn parse_model_list(reply: &Value) -> Option<Vec<String>> {
    let rows = reply["result"]["data"].as_array()?;
    Some(
        rows.iter()
            .filter(|row| row["hidden"].as_bool() != Some(true))
            .filter_map(|row| row["id"].as_str().map(str::to_string))
            .collect(),
    )
}

/// Codex's offer: from an answer younger than `cfg.cache_ms` if there is one,
/// from the ask already running on `flight` if there is one, and otherwise
/// from a new start, which this caller runs.
///
/// A config that cannot be read, or names an MCP server that cannot be turned
/// off, starts nothing and reads as unread. `now` is the clock in unix
/// milliseconds, as in [`crate::usage::check_all`].
pub fn list_models(
    cfg: &UsageProbeConfig,
    flight: &Flight<CodexModels>,
    now: impl Fn() -> i64,
) -> CodexModels {
    once_cached(flight, cfg.cache_ms, &now, || ask(cfg, &now))
}

fn ask(cfg: &UsageProbeConfig, now: &impl Fn() -> i64) -> CodexModels {
    let Ok(argv) = cfg.codex_argv() else {
        return CodexModels::unread();
    };
    let parent = prepare_parent(&cfg.dir);
    in_fresh_folder(&parent, FOLDER_TAG, CodexModels::unread, |dir| {
        converse(
            "Codex",
            &cfg.codex_bin,
            &argv,
            dir,
            cfg.deadline_ms,
            now,
            &[codex_initialize()],
            |_| CodexModels::unread(),
            // A line carrying `method` is the server's own request or
            // notification, whose ids are its own: only replies are read.
            |line, stdin| match line.get("method").map_or(line["id"].as_u64(), |_| None) {
                Some(1) if line.get("error").is_some() => Some(CodexModels::unread()),
                Some(1) => {
                    let next = [
                        serde_json::json!({"method": "initialized", "params": {}}),
                        serde_json::json!({"id": 2, "method": "model/list", "params": {}}),
                    ];
                    for message in next {
                        if send(stdin, &message).is_err() {
                            return Some(CodexModels::unread());
                        }
                    }
                    None
                }
                Some(2) => Some(match parse_model_list(line) {
                    Some(ids) => CodexModels { ids, read: true },
                    None => CodexModels::unread(),
                }),
                _ => None,
            },
        )
    })
}

/// The model a Codex start with no `model` of its own runs, as its
/// `config.toml` in `codex_home` says: the `model` of the profile a top-level
/// `profile` key selects (`[profiles.<name>]`) when that profile names one,
/// otherwise the top-level `model`. `None` when neither is there, or the file
/// is absent or cannot be read.
pub fn configured_model(codex_home: &Path) -> Option<String> {
    let text = std::fs::read_to_string(codex_home.join("config.toml")).ok()?;
    let table: toml::Table = toml::from_str(&text).ok()?;
    let from_profile = table
        .get("profile")
        .and_then(|p| p.as_str())
        .and_then(|name| table.get("profiles")?.get(name)?.get("model")?.as_str());
    from_profile
        .or_else(|| table.get("model")?.as_str())
        .map(str::to_string)
}

//! The models Claude Code offers a launch, asked of Claude itself.
//!
//! Claude answers a `list_models` control request with its catalogue: one row
//! per model, carrying the `value` that `--model` and `/model` take, the
//! `displayName` its own picker shows, and the `resolvedModel` id that the
//! value runs. It answers before any turn and without an `initialize` first,
//! so the control plane asks it exactly as the weekly-limits check asks
//! `get_usage` (`usage.rs`): the same lean argv (no settings source, no MCP
//! server), a fresh empty folder under the same `usage-probe/` parent, the
//! same deadline, the whole process group killed, and one start in flight
//! behind a cache (`harness_probe`). No model turn runs, so asking costs
//! nothing.

use serde_json::Value;

use crate::harness_probe::{converse, in_fresh_folder, once_cached, prepare_parent, Flight};
use crate::usage::UsageProbeConfig;

/// The folder tag a catalogue start runs under, inside `usage-probe/`.
const FOLDER_TAG: &str = "claude-models";

/// The request id of the catalogue request. Only the answer carrying it is
/// read. A running resident's shim asks with the same id, so the same parser
/// reads its answer.
pub const REQUEST_ID: &str = "tunel-list-models";

/// The catalogue request, as written on Claude's stdin.
pub fn request() -> Value {
    serde_json::json!({
        "type": "control_request",
        "request_id": REQUEST_ID,
        "request": {"subtype": "list_models"},
    })
}

/// The catalogue's row for "whatever the account's default is". It names no
/// model of its own (its `resolvedModel` is one of the other rows'), so it is
/// never offered, and it says which row is the default.
const DEFAULT_ROW: &str = "default";

/// The row the wheel opens on when the catalogue's default row names none of
/// the offered models: the alias the launch picker opened on before it read
/// the catalogue.
const FALLBACK_DEFAULT: &str = "opus";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogEntry {
    /// What a launch passes as `--model` and a switch as `/model`.
    pub value: String,
    /// The name the wheel shows: Claude's `displayName`, else the value.
    pub label: String,
    /// The model id the value runs, when Claude says.
    pub resolved: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeCatalog {
    /// The offered rows, in Claude's order.
    pub entries: Vec<CatalogEntry>,
    /// The `value` of the row the wheel opens on with no recent model.
    pub default: Option<String>,
    /// Whether Claude answered a usable catalogue. `false` means the launch
    /// offers the fixed aliases instead.
    pub read: bool,
}

impl ClaudeCatalog {
    fn unread() -> Self {
        Self {
            entries: Vec::new(),
            default: None,
            read: false,
        }
    }
}

fn text(row: &Value, key: &str) -> Option<String> {
    row[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Reads the catalogue from a `list_models` reply (the whole stdout line).
///
/// Returns `None` when the reply is not the successful answer to
/// [`REQUEST_ID`] with a `models` array, when no row is usable, or when no
/// usable row says which model it resolves to. A catalogue without any
/// resolved id is not one this parser was measured against, so the fixed
/// aliases are offered instead.
pub fn parse_catalog(reply: &Value) -> Option<ClaudeCatalog> {
    let response = &reply["response"];
    if reply["type"] != "control_response"
        || response["subtype"] != "success"
        || response["request_id"] != REQUEST_ID
    {
        return None;
    }
    let rows = response["response"]["models"].as_array()?;
    let mut entries: Vec<CatalogEntry> = Vec::new();
    for row in rows {
        let Some(value) = text(row, "value") else {
            continue;
        };
        if value == DEFAULT_ROW || entries.iter().any(|e| e.value == value) {
            continue;
        }
        entries.push(CatalogEntry {
            label: text(row, "displayName").unwrap_or_else(|| value.clone()),
            resolved: text(row, "resolvedModel"),
            value,
        });
    }
    if !entries.iter().any(|e| e.resolved.is_some()) {
        return None;
    }
    let default_model = rows
        .iter()
        .find(|row| row["value"] == DEFAULT_ROW)
        .and_then(|row| text(row, "resolvedModel"));
    let default = default_model
        .and_then(|model| {
            entries
                .iter()
                .find(|e| e.resolved.as_ref() == Some(&model))
                .map(|e| e.value.clone())
        })
        .or_else(|| {
            entries
                .iter()
                .any(|e| e.value == FALLBACK_DEFAULT)
                .then(|| FALLBACK_DEFAULT.to_string())
        });
    Some(ClaudeCatalog {
        entries,
        default,
        read: true,
    })
}

/// Returns Claude's catalogue from an answer younger than `cfg.cache_ms` when
/// one exists, otherwise from the request already running on `flight`, and
/// otherwise from a new Claude start that this caller runs. `now` is the clock
/// in unix milliseconds, as in [`crate::usage::check_all`].
pub fn list_models(
    cfg: &UsageProbeConfig,
    flight: &Flight<ClaudeCatalog>,
    now: impl Fn() -> i64,
) -> ClaudeCatalog {
    once_cached(flight, cfg.cache_ms, &now, || ask(cfg, &now))
}

fn ask(cfg: &UsageProbeConfig, now: &impl Fn() -> i64) -> ClaudeCatalog {
    let request = request();
    let parent = prepare_parent(&cfg.dir);
    in_fresh_folder(&parent, FOLDER_TAG, ClaudeCatalog::unread, |dir| {
        converse(
            "Claude Code",
            &cfg.claude_bin,
            &cfg.claude_argv(),
            dir,
            cfg.deadline_ms,
            now,
            &[request],
            |_| ClaudeCatalog::unread(),
            |line, _stdin| {
                (line["type"] == "control_response" && line["response"]["request_id"] == REQUEST_ID)
                    .then(|| parse_catalog(line).unwrap_or_else(ClaudeCatalog::unread))
            },
        )
    })
}

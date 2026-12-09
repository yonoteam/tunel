//! The models each harness row offers on the launch picker's wheel.

pub mod claude;
pub mod codex;
pub mod recents;

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use proto::harness::{Harness, Provider};
use proto::payload::{LaunchModelEntry, LaunchModelsAnswer, ModelPlace};

use crate::harness_probe::Flight;
use crate::ollama::{self, Limits};
use crate::usage::UsageProbeConfig;
use claude::ClaudeCatalog;
use codex::CodexModels;
use recents::RecentModels;

/// The Claude Code models offered when Claude answers no usable catalogue,
/// and the models the Claude shim offers its in-session switch, as the
/// aliases the harness accepts in `/model`.
///
/// The launch picker reads Claude's own catalogue first (`claude.rs`,
/// `list_models`). These aliases are its fallback: an older Claude without
/// that request, an error, a timeout, or a catalogue whose rows name no
/// resolved model. The fallback offer is incomplete, so a launch naming a
/// model outside it is not refused.
///
/// The same fallback is offered in a resident's in-session switch when Claude
/// answers no usable catalogue. The catalogue itself comes from `list_models`.
///
/// The harness accepts more aliases than these.
/// Deliberate choice: offer `opus`, `sonnet`, `haiku`, and `fable`, excluding `best` and `default`.
///
/// These are aliases, and the harness reports a full id (`claude-opus-5`) for
/// the model it is running. An entry here therefore never equals the reported
/// name, and code on either side of the link must not compare them as if it
/// could.
pub const HARNESS_MODELS: [&str; 4] = ["opus", "sonnet", "haiku", "fable"];

/// One row of the launch picker: a harness, and the provider that serves its
/// model (`None` for the harness's own backend).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaunchRow {
    pub harness: Harness,
    pub provider: Option<Provider>,
}

impl LaunchRow {
    /// The row's key in the recents file and in the answered offers: the
    /// harness's wire word, then `/` and the provider's wire word when there is
    /// a provider.
    pub fn key(&self) -> String {
        match self.provider {
            None => self.harness.as_str().to_string(),
            Some(provider) => format!("{}/{}", self.harness.as_str(), provider.as_str()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub models: Vec<LaunchModelEntry>,
    /// The model the wheel opens on when the row has no recent model: the
    /// harness's own default.
    pub default: Option<String>,
    /// Whether `models` is everything the row can run. A launch naming a model
    /// outside an incomplete offer is not refused, because the source that did
    /// not answer may list it.
    pub complete: bool,
    /// Whether the source of the list did not answer.
    pub unreachable: bool,
}

impl Offer {
    fn unreachable() -> Self {
        Self {
            models: Vec::new(),
            default: None,
            complete: false,
            unreachable: true,
        }
    }
}

/// Where the Ollama row's models are read from.
#[derive(Debug, Clone)]
pub struct OllamaSource {
    pub base: String,
    pub catalog: Option<String>,
    pub limits: Limits,
    pub catalog_timeout: Duration,
}

impl OllamaSource {
    /// The production source: the local Ollama and the configured catalogue,
    /// with the production deadlines.
    pub fn for_control_plane() -> Self {
        Self {
            base: ollama::base_url(),
            catalog: ollama::catalog_url(),
            limits: ollama::LIMITS,
            catalog_timeout: ollama::OLLAMA_CATALOG_TIMEOUT,
        }
    }
}

/// A launch named a model outside the row's last complete offer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotOffered;

/// Builds every row's offer, and holds the last offer answered for each row
/// and the recent models.
pub struct LaunchModels {
    probe: UsageProbeConfig,
    claude_flight: Flight<ClaudeCatalog>,
    codex_flight: Flight<CodexModels>,
    ollama: OllamaSource,
    recents: RecentModels,
    /// The newest offer answered per row key, with the request number it
    /// answered. The launch check reads it.
    answered: Mutex<HashMap<String, (u64, Offer)>>,
    /// Numbers each request in arrival order, before its offer is built.
    asks: AtomicU64,
}

impl LaunchModels {
    pub fn new(probe: UsageProbeConfig, store_dir: &Path, ollama: OllamaSource) -> Self {
        Self {
            probe,
            claude_flight: Flight::default(),
            codex_flight: Flight::default(),
            ollama,
            recents: RecentModels::open(store_dir),
            answered: Mutex::new(HashMap::new()),
            asks: AtomicU64::new(0),
        }
    }

    /// Builds `row`'s current offer. Building it starts Claude or Codex, or
    /// queries Ollama, so the call blocks until they answer or time out. `now`
    /// is the clock in unix milliseconds for the harness checks' cache and
    /// deadline.
    pub fn offer(&self, row: LaunchRow, now: impl Fn() -> i64) -> Offer {
        match (row.harness, row.provider) {
            (_, Some(Provider::Ollama)) => self.ollama_offer(),
            (Harness::ClaudeCode, None) => self.claude_offer(now),
            (Harness::Codex, None) => self.codex_offer(now),
        }
    }

    fn claude_offer(&self, now: impl Fn() -> i64) -> Offer {
        let catalog = claude::list_models(&self.probe, &self.claude_flight, now);
        if !catalog.read {
            return Offer {
                models: HARNESS_MODELS
                    .iter()
                    .map(|alias| LaunchModelEntry {
                        id: alias.to_string(),
                        label: alias.to_string(),
                        place: None,
                    })
                    .collect(),
                default: Some("opus".to_string()),
                complete: false,
                unreachable: false,
            };
        }
        Offer {
            models: catalog
                .entries
                .into_iter()
                .map(|e| LaunchModelEntry {
                    id: e.value,
                    label: e.label,
                    place: None,
                })
                .collect(),
            default: catalog.default,
            complete: true,
            unreachable: false,
        }
    }

    fn codex_offer(&self, now: impl Fn() -> i64) -> Offer {
        let listed = codex::list_models(&self.probe, &self.codex_flight, now);
        if !listed.read {
            return Offer::unreachable();
        }
        let mut ids = listed.ids;
        // A launch with no model chosen runs the model named in `config.toml`,
        // whether or not Codex lists it, so that model is offered and the
        // wheel opens on it. It is appended after Codex's own order as an
        // ordinary row.
        let configured = codex::configured_model(&self.probe.codex_home);
        if let Some(model) = &configured {
            if !ids.contains(model) {
                ids.push(model.clone());
            }
        }
        Offer {
            default: configured.or_else(|| ids.first().cloned()),
            models: ids
                .into_iter()
                .map(|id| LaunchModelEntry {
                    label: id.clone(),
                    id,
                    place: None,
                })
                .collect(),
            complete: true,
            unreachable: false,
        }
    }

    fn ollama_offer(&self) -> Offer {
        let source = &self.ollama;
        let found = match ollama::discover_within(
            &source.base,
            source.catalog.as_deref(),
            source.limits,
            source.catalog_timeout,
        ) {
            Ok(found) => found,
            Err(error) => {
                tracing::warn!(?error, "Ollama did not answer for the launch offer");
                return Offer::unreachable();
            }
        };
        let default = found
            .models
            .iter()
            .find(|m| !m.cloud)
            .or_else(|| found.models.first())
            .map(|m| m.id.clone());
        Offer {
            models: found
                .models
                .into_iter()
                .map(|m| LaunchModelEntry {
                    id: m.id,
                    label: m.label,
                    place: Some(if m.cloud {
                        ModelPlace::Cloud
                    } else {
                        ModelPlace::Local
                    }),
                })
                .collect(),
            default,
            complete: found.catalogue_read,
            unreachable: false,
        }
    }

    /// Answers a `launch_models` request for `row` with its offer and the
    /// row's recent models that the offer still contains, newest first. The
    /// offer is stored as the row's last answered offer for
    /// [`Self::check_offered`]. A recent model no longer offered is left out of
    /// the answer and kept on disk.
    ///
    /// Two requests for one row can overlap, and the older can finish last.
    /// Its offer is still sent to its requester, but it is stored only when no
    /// newer request's offer is stored already, so the check reads the
    /// newest.
    pub fn answer(&self, row: LaunchRow, nonce: &str, now: impl Fn() -> i64) -> LaunchModelsAnswer {
        let ask = self.asks.fetch_add(1, Ordering::Relaxed);
        let offer = self.offer(row, now);
        let recent = self
            .recents
            .list(row)
            .into_iter()
            .filter(|id| offer.models.iter().any(|m| &m.id == id))
            .collect();
        let answer = LaunchModelsAnswer {
            nonce: nonce.to_string(),
            models: offer.models.clone(),
            recent,
            default: offer.default.clone(),
            unreachable: offer.unreachable,
        };
        let mut answered = self.answered.lock().unwrap_or_else(|e| e.into_inner());
        match answered.get(&row.key()) {
            Some((kept, _)) if *kept > ask => {}
            _ => {
                answered.insert(row.key(), (ask, offer));
            }
        }
        answer
    }

    pub fn check_offered(&self, row: LaunchRow, harness_model: &str) -> Result<(), NotOffered> {
        let answered = self.answered.lock().unwrap_or_else(|e| e.into_inner());
        match answered.get(&row.key()) {
            Some((_, offer))
                if offer.complete && !offer.models.iter().any(|m| m.id == harness_model) =>
            {
                Err(NotOffered)
            }
            _ => Ok(()),
        }
    }

    /// Records a successful launch, or a switch the harness accepted, of `row`
    /// to `harness_model`.
    pub fn record(&self, row: LaunchRow, harness_model: &str) {
        self.recents.record(row, harness_model);
    }

    /// Lets a test hold a recents file write.
    #[cfg(feature = "testing")]
    pub fn recents(&self) -> &RecentModels {
        &self.recents
    }
}

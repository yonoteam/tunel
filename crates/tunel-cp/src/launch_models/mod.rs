//! What a launch can offer to run: the models each harness row puts on the
//! launch picker's wheel.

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
use codex::CodexModels;
use recents::RecentModels;

/// The models this shim offers, in the vocabulary the harness switches by.
///
/// A constant, and deliberately not a list read from the harness. The harness
/// does enumerate its own models — `/model` with no argument answers
/// `Available: sonnet, opus, haiku, fable, best, …` — but it answers as an
/// assistant message, so asking would post that list into the operator's own
/// conversation and spend a turn in the transcript they are reading. The
/// captured answer is a probe capture of 31 August 2026, which also shows
/// why parsing it would be a parse of prose the harness is free to reword.
///
/// It is four entries where the harness names more because four is what the
/// operator chose; `best` and `default` were rejected by name.
///
/// These are aliases, and the harness reports a full id (`claude-opus-5`) for
/// the model it is running. An entry here therefore never compares equal to
/// the reported name, and nothing on either side of the link may pretend it
/// does.
pub const HARNESS_MODELS: [&str; 4] = ["opus", "sonnet", "haiku", "fable"];

/// One row of the launch picker: a harness, and who serves its model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaunchRow {
    pub harness: Harness,
    pub provider: Option<Provider>,
}

impl LaunchRow {
    /// The row's name in the recents file and the remembered offers: the
    /// harness's word, then `/` and the provider's word when there is one.
    pub fn key(&self) -> String {
        match self.provider {
            None => self.harness.as_str().to_string(),
            Some(provider) => format!("{}/{}", self.harness.as_str(), provider.as_str()),
        }
    }
}

/// What one row offers right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub models: Vec<LaunchModelEntry>,
    /// The model the wheel opens on when nothing has been used yet: the
    /// harness's own default.
    pub default: Option<String>,
    /// Whether `models` is everything the row can run. A launch naming a model
    /// outside an incomplete offer is not refused, since the part that did not
    /// answer may list it.
    pub complete: bool,
    /// The source of the list did not answer.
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
    /// The control plane's: the local Ollama and the catalogue in force, under
    /// production's deadlines.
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

/// Every row's offer, the last offer each row answered, and the recents.
pub struct LaunchModels {
    probe: UsageProbeConfig,
    codex_flight: Flight<CodexModels>,
    ollama: OllamaSource,
    recents: RecentModels,
    /// The newest offer answered per row key, read by the launch check,
    /// beside the ask number it was answered for.
    answered: Mutex<HashMap<String, (u64, Offer)>>,
    /// Numbers each ask in arrival order, before its offer is built.
    asks: AtomicU64,
}

impl LaunchModels {
    pub fn new(probe: UsageProbeConfig, store_dir: &Path, ollama: OllamaSource) -> Self {
        Self {
            probe,
            codex_flight: Flight::default(),
            ollama,
            recents: RecentModels::open(store_dir),
            answered: Mutex::new(HashMap::new()),
            asks: AtomicU64::new(0),
        }
    }

    /// What `row` offers now. Codex is started and Ollama asked, so this
    /// blocks for as long as those take; `now` is the clock in unix
    /// milliseconds for the Codex check's cache and deadline.
    pub fn offer(&self, row: LaunchRow, now: impl Fn() -> i64) -> Offer {
        match (row.harness, row.provider) {
            (_, Some(Provider::Ollama)) => self.ollama_offer(),
            (Harness::ClaudeCode, None) => Offer {
                models: HARNESS_MODELS
                    .iter()
                    .map(|alias| LaunchModelEntry {
                        id: alias.to_string(),
                        label: alias.to_string(),
                        place: None,
                    })
                    .collect(),
                default: Some("opus".to_string()),
                complete: true,
                unreachable: false,
            },
            (Harness::Codex, None) => self.codex_offer(now),
        }
    }

    fn codex_offer(&self, now: impl Fn() -> i64) -> Offer {
        let listed = codex::list_models(&self.probe, &self.codex_flight, now);
        if !listed.read {
            return Offer::unreachable();
        }
        let mut ids = listed.ids;
        // The model `config.toml` names is what an untouched launch runs
        // today, listed or not, so it is offered and the wheel opens on it.
        // Appended after Codex's own order, as an ordinary row.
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

    /// The answer to a `launch_models` for `row`: its offer, which is kept as
    /// the row's last answered offer for [`Self::check_offered`], and the
    /// row's recent models that the offer still holds, newest first. A recent
    /// model no longer offered is left out here and kept on disk.
    ///
    /// Two asks for one row can overlap, and the older can finish last. Its
    /// offer is still sent to its asker, but it is kept only when no newer
    /// ask's offer has been kept already, so the check reads the newest.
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

    /// Whether a launch of `row` on `harness_model` may go ahead. Does no I/O:
    /// it reads only the last offer answered for the row. With none, or one
    /// that was incomplete, the launch goes ahead; only a complete offer that
    /// lacks the model refuses it.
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

    /// Records a successful launch or an accepted switch of `row` to
    /// `harness_model`.
    pub fn record(&self, row: LaunchRow, harness_model: &str) {
        self.recents.record(row, harness_model);
    }

    /// The recents, for a test to hold a write on.
    #[cfg(feature = "testing")]
    pub fn recents(&self) -> &RecentModels {
        &self.recents
    }
}

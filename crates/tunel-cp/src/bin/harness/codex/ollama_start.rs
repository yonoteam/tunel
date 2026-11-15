use std::time::Duration;

/// What a resident on Ollama learned from Ollama before its app-server
/// started.
pub(crate) struct OllamaLaunch {
    /// The context window Ollama serves the chosen model with, where it could
    /// be read.
    pub window: Option<u64>,
    /// This session's Codex model catalog, one entry per offered model, where
    /// it could be written. Without it every turn on a model Codex does not
    /// know prints its fallback-metadata warning.
    pub catalog: Option<std::path::PathBuf>,
}

/// What a resident on Ollama is offered and started with.
pub(super) struct OllamaStart {
    pub(super) launch: OllamaLaunch,
    /// Ollama's own names, which is what the operator may switch between.
    /// Empty when Ollama did not answer, which the phone reads as "no list".
    pub(super) offer: Vec<String>,
}

/// Ask Ollama, once, before the app-server starts: what it runs is the offer,
/// the chosen model's served window goes on the argv, and a catalog naming
/// every offered model is written for Codex.
///
/// The offer is the shared discovery's (`ollama::discover_within`): this
/// computer's models, then the cloud catalogue's under their run names. The
/// launched model is always in it, even when the catalogue did not answer,
/// and is a cloud one when discovery says so or, absent from it, when its
/// name has a cloud tag. A cloud model's window is read from `/api/show`, and
/// it is never loaded here.
///
/// **`model/list` is not the offer for this provider**: measured, it answers
/// OpenAI's models under the Ollama provider. Nothing here refuses a start:
/// an Ollama that is down still lets the thread open, and its first turn then
/// fails in Ollama's own words, which is where the operator can read them.
/// A local Ollama that does not answer leaves no offer, no window and no
/// catalog, since a load would only wait on the same silence.
pub(super) fn ask_ollama(
    base: &str,
    catalog: Option<&str>,
    limits: tunel_cp::ollama::Limits,
    catalog_timeout: Duration,
    harness_model: Option<&str>,
    catalog_dir: &std::path::Path,
    model_id: &str,
) -> OllamaStart {
    let discovered = match tunel_cp::ollama::discover_within(base, catalog, limits, catalog_timeout)
    {
        Ok(discovered) => discovered,
        Err(err) => {
            tracing::warn!(
                ?err,
                "Ollama did not list its models; this session offers none"
            );
            return OllamaStart {
                launch: OllamaLaunch {
                    window: None,
                    catalog: None,
                },
                offer: Vec::new(),
            };
        }
    };
    let mut offer: Vec<String> = discovered.models.iter().map(|m| m.id.clone()).collect();
    let window = harness_model.and_then(|model| {
        let cloud = match discovered.models.iter().find(|m| m.id == model) {
            Some(listed) => listed.cloud,
            None => {
                offer.push(model.to_string());
                tunel_cp::ollama::is_cloud_name(model)
            }
        };
        tunel_cp::ollama::served_window_within(base, model, cloud, limits)
    });
    if window.is_none() {
        tracing::warn!(
            ?harness_model,
            "no context window read from Ollama; the ring uses Codex's own figure"
        );
    }
    let path = super::catalog::catalog_path(catalog_dir, model_id);
    let catalog = match super::catalog::write_catalog(&path, &offer) {
        Ok(()) => Some(path),
        Err(err) => {
            tracing::warn!(
                ?err,
                path = %path.display(),
                "the Codex model catalog could not be written; Codex runs these models on fallback metadata"
            );
            None
        }
    };
    OllamaStart {
        launch: OllamaLaunch { window, catalog },
        offer,
    }
}

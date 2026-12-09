use std::time::Duration;

/// The values read from Ollama, and the catalog written, before an Ollama
/// resident's app-server starts.
pub(crate) struct OllamaLaunch {
    /// The context window Ollama serves the chosen model with, or `None` when
    /// it could not be read.
    pub window: Option<u64>,
    /// This session's Codex model catalog, one entry per offered model, or
    /// `None` when it could not be written. Without it every turn on a model
    /// missing from Codex's catalog prints the fallback-metadata warning.
    pub catalog: Option<std::path::PathBuf>,
}

/// The model list offered to an Ollama resident and the values it starts with.
pub(super) struct OllamaStart {
    pub(super) launch: OllamaLaunch,
    /// Ollama's own model names, the ones the operator may switch between.
    /// Empty when Ollama did not answer, which the phone shows as "no list".
    pub(super) offer: Vec<String>,
}

/// Queries Ollama once, before the app-server starts. The models it lists
/// become the offer, the chosen model's served window goes on the argv, and a
/// catalog naming every offered model is written for Codex.
///
/// `service_length` is the local Ollama service's `OLLAMA_CONTEXT_LENGTH`,
/// which lets a local model's window be known without loading it.
///
/// The offer comes from the shared discovery (`ollama::discover_within`): this
/// computer's models, then the cloud catalogue's models under their run names.
/// The launched model is always in the offer, even when the catalogue did not
/// answer. It counts as a cloud model when discovery lists it as one or, when
/// discovery does not list it, when its name has a cloud tag. A cloud model's
/// window is read from `/api/show`, and this function never loads it.
///
/// **`model/list` is not the offer for this provider**: measured, it returns
/// OpenAI's models under the Ollama provider. Nothing here refuses a start.
/// When Ollama is down the thread still opens, and its first turn fails with
/// Ollama's own error text, which the operator can read in the trace. A local
/// Ollama that does not answer the listing leaves no offer, no window and no
/// catalog, because a window request would wait on the same unresponsive
/// server.
#[allow(clippy::too_many_arguments)]
pub(super) fn ask_ollama(
    base: &str,
    catalog: Option<&str>,
    limits: tunel_cp::ollama::Limits,
    catalog_timeout: Duration,
    harness_model: Option<&str>,
    catalog_dir: &std::path::Path,
    model_id: &str,
    service_length: Option<u64>,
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
        tunel_cp::ollama::served_window_within(base, model, cloud, limits, service_length)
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

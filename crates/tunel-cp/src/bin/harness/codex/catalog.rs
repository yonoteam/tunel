//! A Codex model catalog for the models an Ollama session offers.
//!
//! Codex carries a catalog of OpenAI models, and a model outside it runs on
//! generic ("fallback") settings while every turn prints "Model metadata for
//! `<model>` not found. Defaulting to fallback metadata". Codex accepts a
//! replacement catalog through `-c model_catalog_json=<path>`, so an Ollama
//! session is given one entry per model it offers.
//!
//! Each entry's `base_instructions` is Codex's own first developer message
//! under fallback metadata, generated from a real `codex exec` capture by
//! a script that diffs the request Codex sends under each catalog. The other fields (`ollama-catalog-entry.json`) are
//! the ones Codex requires of an entry. With both, the request Codex sends was
//! measured equal to the fallback one apart from message ids, the cache key,
//! client metadata and `spawn_agent`'s list of model overrides (which names the
//! catalog's models, since the catalog replaces Codex's own). That holds for
//! the Codex build the text was taken from; the same script's default mode is
//! the check that says when an update has changed it.
//!
//! The file is written per session into a directory the caller names, never
//! into the operator's `~/.codex`.

use std::io;
use std::path::{Path, PathBuf};

/// Codex's own first developer message under fallback metadata.
pub const FALLBACK_INSTRUCTIONS: &str = include_str!("ollama-fallback-instructions.txt");

/// Every field of an entry except `slug`, `display_name` and
/// `base_instructions`, which are filled per model.
const ENTRY_TEMPLATE: &str = include_str!("ollama-catalog-entry.json");

/// `{"models":[…]}` with one entry per id, each named by the id itself.
pub fn catalog_json(ids: &[String]) -> String {
    let template: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(ENTRY_TEMPLATE).expect("the entry template is a JSON object");
    let models: Vec<serde_json::Value> = ids
        .iter()
        .map(|id| {
            let mut entry = template.clone();
            entry.insert("slug".into(), id.as_str().into());
            entry.insert("display_name".into(), id.as_str().into());
            entry.insert("base_instructions".into(), FALLBACK_INSTRUCTIONS.into());
            serde_json::Value::Object(entry)
        })
        .collect();
    serde_json::json!({ "models": models }).to_string()
}

/// Where a session's catalog lives inside `dir`.
pub fn catalog_path(dir: &Path, model_id: &str) -> PathBuf {
    dir.join(format!("tunel-codex-catalog-{model_id}.json"))
}

/// Writes the catalog for `ids` to `path`, atomically and owner-only.
pub fn write_catalog(path: &Path, ids: &[String]) -> io::Result<()> {
    tunel_cp::lockfile::write_replacing(path, &catalog_json(ids))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_entry_per_model_named_by_its_id_carrying_the_fallback_text() {
        // The operator, seeing Codex's warning on a Gemma session: "why does
        // Gemma show this in every message I send?"
        let ids = vec!["gemma4:e4b".to_string(), "glm-5.3:cloud".to_string()];
        let catalog: serde_json::Value = serde_json::from_str(&catalog_json(&ids)).unwrap();
        let models = catalog["models"].as_array().expect("a models array");
        assert_eq!(models.len(), 2);
        for (entry, id) in models.iter().zip(&ids) {
            assert_eq!(entry["slug"], id.as_str());
            assert_eq!(entry["display_name"], id.as_str());
            assert_eq!(entry["base_instructions"], FALLBACK_INSTRUCTIONS);
            assert_eq!(
                entry["shell_type"], "default",
                "the template's fields are carried"
            );
        }
        assert!(
            FALLBACK_INSTRUCTIONS.starts_with("You are a coding agent running in the Codex CLI")
        );
        assert_eq!(
            catalog_path(Path::new("/run/x"), "tunel-abcd"),
            Path::new("/run/x/tunel-codex-catalog-tunel-abcd.json")
        );
    }
}

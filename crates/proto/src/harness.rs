//! The harness a resident runs. Every match on `Harness` has no catch-all
//! arm, so adding a third variant fails to compile at each match that must
//! handle it.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Harness {
    #[default]
    ClaudeCode,
    Codex,
}

impl Harness {
    /// True for the harness a payload that names no harness refers to.
    ///
    /// Serialization omits the field when this is true. Writing
    /// `"claude-code"` on every row would change the bytes of every existing
    /// activity map and every checked-in exemplar, and the map is published
    /// only when its bytes change. `reason` and `pending_approvals` on
    /// `ModelRow` are omitted for the same reason.
    pub fn is_default(&self) -> bool {
        matches!(self, Harness::ClaudeCode)
    }

    /// Every harness except this one.
    ///
    /// A resident runs one harness and often runs another as a tool, so
    /// several decisions concern the other harnesses. The launcher's write
    /// boundary is the one where an omission matters: a nested harness with
    /// no writable state of its own fails in a way that looks like a broken
    /// harness.
    ///
    /// The match has no catch-all arm, so a third variant fails to compile
    /// here until its answer is written. A hard-coded list of every variant
    /// would compile and omit the new one.
    pub fn others(self) -> &'static [Harness] {
        match self {
            Harness::ClaudeCode => &[Harness::Codex],
            Harness::Codex => &[Harness::ClaudeCode],
        }
    }

    /// The word the wire, the registry and the app all use for this harness.
    pub fn as_str(self) -> &'static str {
        match self {
            Harness::ClaudeCode => "claude-code",
            Harness::Codex => "codex",
        }
    }
}

/// The service that serves a harness's model when it is not the harness's
/// own vendor. An absent provider means the harness's default service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Provider {
    Ollama,
}

impl Provider {
    /// The word the wire, the registry and the app all use for this provider.
    pub fn as_str(self) -> &'static str {
        match self {
            Provider::Ollama => "ollama",
        }
    }

    /// Returns `None` for a word this build does not recognise. A launch
    /// carries the provider as a string so that an unknown word reaches the
    /// launch path and is refused there with a reason.
    pub fn from_word(word: &str) -> Option<Provider> {
        match word {
            "ollama" => Some(Provider::Ollama),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_provider_word_round_trips_and_an_unknown_one_is_none() {
        assert_eq!(Provider::from_word("ollama"), Some(Provider::Ollama));
        assert_eq!(Provider::from_word("openrouter"), None);
        assert_eq!(Provider::Ollama.as_str(), "ollama");
        assert_eq!(
            serde_json::to_string(&Provider::Ollama).unwrap(),
            "\"ollama\""
        );
    }

    #[test]
    fn each_harness_has_the_wire_word_the_app_and_the_launcher_agree_on() {
        assert_eq!(
            serde_json::to_string(&Harness::ClaudeCode).unwrap(),
            "\"claude-code\""
        );
        assert_eq!(serde_json::to_string(&Harness::Codex).unwrap(), "\"codex\"");
    }

    #[test]
    fn an_unknown_harness_word_is_refused_rather_than_defaulted() {
        // A launch names a process that gets write authority over a directory.
        // A word this build does not recognise must not be read as Claude.
        assert!(serde_json::from_str::<Harness>("\"gpt-5-cli\"").is_err());
    }

    #[test]
    fn the_default_is_claude_so_a_phone_that_predates_the_field_still_launches() {
        assert_eq!(Harness::default(), Harness::ClaudeCode);
    }

    #[test]
    fn a_harness_is_never_among_the_others() {
        // The launcher unions a harness with its others to build one write
        // boundary. If a harness listed itself, the union would still be
        // correct and nothing downstream would fail, so only this test detects
        // the mistake.
        for harness in [Harness::ClaudeCode, Harness::Codex] {
            assert!(
                !harness.others().contains(&harness),
                "{harness:?} names itself among the harnesses it is not"
            );
        }
    }

    #[test]
    fn the_default_harness_stays_off_the_wire_so_existing_bytes_do_not_move() {
        // A row with no harness field is a Claude row. Writing the field on
        // every row would change every activity map's bytes, and the map is
        // published only when its bytes change.
        assert!(Harness::ClaudeCode.is_default());
        assert!(!Harness::Codex.is_default());
    }
}

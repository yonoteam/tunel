//! Which harness a resident is. Two values, matched exhaustively everywhere:
//! there is no catch-all arm, so a third harness cannot be added without every
//! match failing to compile — which is where the places that need to learn
//! about it announce themselves.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Harness {
    #[default]
    ClaudeCode,
    Codex,
}

impl Harness {
    /// Whether this is the harness a payload naming none is talking about.
    ///
    /// Used to keep it off the wire when it is. A field that serialized
    /// `"claude-code"` on every row would rewrite the bytes of every existing
    /// activity map and every checked-in exemplar, and the map is published
    /// only when its bytes change — the same reasoning `reason` and
    /// `pending_approvals` already carry on `ModelRow`.
    pub fn is_default(&self) -> bool {
        matches!(self, Harness::ClaudeCode)
    }

    /// The harnesses this one is not.
    ///
    /// A resident runs one harness and routinely drives another as a tool, so
    /// several decisions are about the *other* harnesses rather than its own —
    /// the launcher's write boundary is the one that bites, because a nested
    /// harness with no writable state of its own fails in a way that looks
    /// like a broken harness.
    ///
    /// An exhaustive match with no catch-all arm, for the same reason as every
    /// other match on this enum: a third harness cannot be added without this
    /// answer being given for it. A hard-coded list of every variant would
    /// compile perfectly while silently omitting the new one.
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

/// Who serves the model a harness talks to, when it is not the harness's own
/// vendor. Absent everywhere means the harness's default service.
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

    /// The provider a word names, or `None` for a word this build does not
    /// know. A launch carries the word as a string so that an unknown one
    /// reaches the launch path and is refused there with a reason.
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
        // A word this build does not know must not quietly become Claude.
        assert!(serde_json::from_str::<Harness>("\"gpt-5-cli\"").is_err());
    }

    #[test]
    fn the_default_is_claude_so_a_phone_that_predates_the_field_still_launches() {
        assert_eq!(Harness::default(), Harness::ClaudeCode);
    }

    #[test]
    fn a_harness_is_never_among_the_others() {
        // The launcher unions a harness with its others to build one write
        // boundary. If a harness named itself the union would still be
        // correct, so nothing downstream would fail — this is the only place
        // the mistake is visible.
        for harness in [Harness::ClaudeCode, Harness::Codex] {
            assert!(
                !harness.others().contains(&harness),
                "{harness:?} names itself among the harnesses it is not"
            );
        }
    }

    #[test]
    fn the_default_harness_stays_off_the_wire_so_existing_bytes_do_not_move() {
        // A row that says nothing about its harness is a Claude row. Saying so
        // explicitly on every row would rewrite every activity map's bytes,
        // and the map is published only when its bytes change.
        assert!(Harness::ClaudeCode.is_default());
        assert!(!Harness::Codex.is_default());
    }
}

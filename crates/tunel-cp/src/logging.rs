//! The log filter shared by the `tunel-cp` binary and the test harness.

use tracing_subscriber::filter::Targets;

/// The filter for `directives` (the value of `RUST_LOG`) when it is present and
/// parses, otherwise the one for `default`.
///
/// # Panics
///
/// If `default` does not parse; it is a literal the caller wrote.
pub fn log_targets(directives: Option<&str>, default: &str) -> Targets {
    directives
        .and_then(|directives| directives.parse().ok())
        .unwrap_or_else(|| default.parse().expect("default log filter"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tracing::Level;

    #[test]
    fn without_directives_the_default_applies() {
        let targets = log_targets(None, "info");
        assert!(targets.would_enable("tunel_cp", &Level::INFO));
        assert!(!targets.would_enable("tunel_cp", &Level::DEBUG));
    }

    #[test]
    fn directives_override_the_default() {
        let targets = log_targets(Some("info,tunel_cp=trace"), "info");
        assert!(targets.would_enable("tunel_cp", &Level::TRACE));
        assert!(!targets.would_enable("other", &Level::DEBUG));
    }

    #[test]
    fn unparsable_directives_fall_back_to_the_default() {
        let targets = log_targets(Some("tunel_cp=loud=x"), "info");
        assert!(targets.would_enable("tunel_cp", &Level::INFO));
        assert!(!targets.would_enable("tunel_cp", &Level::DEBUG));
    }
}

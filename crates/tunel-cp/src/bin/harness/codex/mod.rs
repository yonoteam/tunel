//! The Codex harness shim.
//!
//! The code is split into three modules because their failures differ.
//! The module `rpc` is the transport: newline-delimited JSON-RPC over the app-server's
//! stdio, with request ids correlated to replies and deadlines enforced.
//! The module `session` runs the conversation: the handshake, the thread, the turns, and
//! the trace record each notification produces. The module `approvals` turns a request
//! the server is blocked on into a card and sends the operator's answer back.
//!
//! Everything here targets one measured build of `codex app-server`. Its
//! behaviour was probed on 23 August 2026 and must be re-measured for another
//! version. That probe found the server sends fields its own generated types
//! do not list, so nothing in this module refuses a message for carrying
//! unexpected fields.

pub mod approvals;
pub mod catalog;
pub(super) mod children;
mod ollama_start;
pub mod rpc;
pub mod session;

use tunel_cp::adapter::ShimToCp;

use super::{StartFailure, HARNESS_NOT_RUNNABLE};

/// Builds the `harness_failed` trace record for a harness that could not be
/// executed at all, followed by the `Exited` message that ends the unit.
///
/// The record names the binary under `harness_bin`, the key the launch spec,
/// the shim's flag and Claude's record also use. A `claude_bin` key would make
/// a Codex resident's failure read `claude_bin: /usr/bin/codex`, naming a
/// setting that does not exist for Codex. The operator's config keys remain
/// `claude_bin` and `codex_bin`, one per harness: the record names the program
/// that failed, and the config names the program to run.
pub fn could_not_start(model_id: &str, harness_bin: &str, err: std::io::Error) -> StartFailure {
    StartFailure {
        records: vec![
            ShimToCp::Trace {
                model_id: model_id.to_string(),
                record: serde_json::json!({
                    "type": "tunel",
                    "subtype": "harness_failed",
                    "harness_bin": harness_bin,
                    "error": err.to_string(),
                }),
            },
            ShimToCp::Exited {
                model_id: model_id.to_string(),
                code: HARNESS_NOT_RUNNABLE,
            },
        ],
        error: anyhow::Error::from(err)
            .context(format!("could not run the harness {harness_bin:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_codex_that_cannot_be_run_names_the_setting_the_operator_has_to_change() {
        // Guards against a false sentence on the operator's screen: a Codex
        // resident reporting a `claude_bin` setting it does not have. Both
        // harnesses write `harness_bin`, so the `claude_bin` assertion no
        // longer distinguishes them. It remains as a minimum check, and the
        // `harness_bin` assertion is the evidence.
        let failure = could_not_start(
            "tunel-abcd",
            "/usr/bin/codex",
            std::io::Error::from_raw_os_error(2),
        );
        let ShimToCp::Trace { record, .. } = &failure.records[0] else {
            panic!("the first record is the account of the failure");
        };
        assert_eq!(record["subtype"], "harness_failed");
        assert_eq!(record["harness_bin"], "/usr/bin/codex");
        assert!(
            record.get("claude_bin").is_none(),
            "a Codex resident's failure named Claude's setting: {record}"
        );
        assert!(
            record["error"].as_str().is_some_and(|e| !e.is_empty()),
            "the reason reaches the phone through this field: {record}"
        );
    }

    #[test]
    fn a_harness_that_never_ran_still_reports_an_exit() {
        // Without the `Exited` message the resident stays `starting` on the
        // activity map indefinitely: the trace record gives the reason, but
        // nothing ends the resident.
        let failure = could_not_start(
            "tunel-abcd",
            "/usr/bin/codex",
            std::io::Error::from_raw_os_error(2),
        );
        assert_eq!(
            failure.records[1],
            ShimToCp::Exited {
                model_id: "tunel-abcd".into(),
                code: HARNESS_NOT_RUNNABLE,
            }
        );
    }
}

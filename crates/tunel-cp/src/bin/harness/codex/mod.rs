//! Codex, behind the harness seam.
//!
//! Split three ways, because the three things it has to do fail differently.
//! `rpc` is the transport: newline-delimited JSON-RPC over the app-server's
//! stdio, ids correlated, deadlines kept. `session` is the conversation:
//! the handshake, the thread, the turns, and what a notification means to a
//! trace. `approvals` is the part a person answers: a request the server is
//! blocked on, turned into a card and back again.
//!
//! Everything here targets one measured build of `codex app-server`. Its
//! behaviour was probed on 23 August 2026
//! and has to be re-measured against another version — in particular that the
//! server sends fields its own generated types do not list, which is why
//! nothing in this module refuses a message for carrying more than expected.

pub mod approvals;
pub mod catalog;
pub(super) mod children;
mod ollama_start;
pub mod rpc;
pub mod session;

use tunel_cp::adapter::ShimToCp;

use super::{StartFailure, HARNESS_NOT_RUNNABLE};

/// The account a resident's own trace carries when its harness could not be
/// executed at all, plus the exit that ends the unit.
///
/// The binary is named as `harness_bin` — the same word the launch spec and
/// the shim's own flag use for "the program this resident runs", and now the
/// same word Claude's record uses too. It was chosen here first: Claude's
/// record called it `claude_bin`, and borrowing that key would have had a
/// Codex resident's only account of its own failure read
/// `claude_bin: /usr/bin/codex`, naming a setting that does not exist. The
/// operator's *config* keys are still `claude_bin` and `codex_bin`, one per
/// harness — a record says which program failed, a config says which program
/// to run, and they are not the same question.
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
        // The failure this guards is a sentence on the operator's screen that
        // is simply false: a Codex resident reporting a `claude_bin` it does
        // not have and cannot be given. Both harnesses now write
        // `harness_bin`, so the `claude_bin` check below no longer
        // distinguishes them — it is kept as a floor, not as the evidence.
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
        // Without it the resident sits on the activity map as `starting`
        // forever: the trace record says why, but nothing says it is over.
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

//! One minimal valid payload for every signed action word.
//!
//! Shared by test targets in more than one crate, each of which includes it
//! with `#[path]`. It depends on nothing but `serde_json` and `std`, so a crate
//! that includes it needs no extra dev-dependency.
//!
//! Each payload carries only the fields its action requires, a nonce of
//! `"n-<action>"`, and an `issued_at` of now, so it is fresh when it is built.
//! A caller that needs another stamp or another nonce overwrites the field.

#![allow(dead_code)]

/// Every word a signed payload's `action` field may hold.
///
/// A copy of the action words in `proto::command::CommandKind`'s table, kept
/// as a `const` so the test targets that include this file can iterate it.
/// `the_shared_signed_action_words_are_the_tables` (`proto/tests/command.rs`)
/// fails when the two differ in either direction.
pub const SIGNED_ACTION_WORDS: [&str; 19] = [
    "dictate_begin",
    "stop",
    "approval_response",
    "launch",
    "resume",
    "forget",
    "forget_many",
    "deploy",
    "deploy_enroll",
    "preview",
    "compact",
    "set_harness_model",
    "revoke_device",
    "cancel_native",
    "usage_limits",
    "launch_models",
    "open_app",
    "root_response",
    "write_file",
];

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the clock is after the epoch")
        .as_millis() as u64
}

/// A minimal payload for `action` that parses as that action.
///
/// Panics on a word that is not a signed action, so a caller iterating a list
/// of its own finds out which word it got wrong.
pub fn minimal(action: &str) -> serde_json::Value {
    let fields = match action {
        "dictate_begin" => serde_json::json!({
            "model_id": "tunel-a1b2", "request_id": "dictation-1",
            "left_context": "", "right_context": "",
        }),
        "stop" | "resume" | "forget" | "compact" => serde_json::json!({ "model_id": "tunel-a1b2" }),
        "approval_response" => serde_json::json!({
            "model_id": "tunel-a1b2", "request_id": "r1", "decision": "decline",
        }),
        "launch" => serde_json::json!({ "path": "/srv/work/a" }),
        "forget_many" => serde_json::json!({ "model_ids": ["tunel-a1b2"] }),
        "deploy" => serde_json::json!({
            "request_id": "a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6",
            "bundle_sha256": "b".repeat(64),
            "serial": 3,
            "deploy_sig": "c2lnbmF0dXJlLWJ5dGVzLXBsYWNlaG9sZGVyLTY0Ynl0ZXMtbG9uZy1wYWRkZWQtb3V0IQ==",
        }),
        "deploy_enroll" => serde_json::json!({ "deploy_pub": "deploy-pub-key-bytes" }),
        "preview" => serde_json::json!({ "model_id": "tunel-a1b2", "path": "docs/report.pdf" }),
        "set_harness_model" => serde_json::json!({
            "model_id": "tunel-a1b2", "harness_model": "sonnet",
        }),
        "revoke_device" => serde_json::json!({ "device_id": "dev-other-1" }),
        "cancel_native" => serde_json::json!({
            "model_id": "native-0123456789abcdef", "native_generation": 4,
        }),
        "usage_limits" | "launch_models" => serde_json::json!({}),
        "open_app" => serde_json::json!({
            "model_id": "tunel-a1b2", "path": "site",
            "screen": "0123456789abcdef0123456789abcdef",
        }),
        "root_response" => serde_json::json!({ "request_id": "rr-a1b2c3", "decision": "decline" }),
        "write_file" => serde_json::json!({
            "model_id": "tunel-a1b2", "path": "notes.md", "upload_id": "0123456789abcdef",
            "part": 0, "parts": 1, "base_sha256": "e".repeat(64), "text": "",
        }),
        other => panic!("{other:?} is not a signed action word"),
    };
    let mut payload = fields;
    payload["action"] = serde_json::json!(action);
    payload["nonce"] = serde_json::json!(format!("n-{action}"));
    payload["issued_at"] = serde_json::json!(now_ms());
    payload
}

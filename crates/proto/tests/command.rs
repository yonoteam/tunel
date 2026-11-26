//! The command table, the single definition of each phone command.
//!
//! Every test here iterates [`CommandKind::ALL`] rather than a list of its
//! own, so every rule applies to a kind as soon as it is added to the table.
//! The one hand-written list is `EVERY` in `all_lists_every_kind_once`, paired
//! with a `match` that has no catch-all arm, so a variant added to the enum
//! does not compile until it has an arm there.

#[path = "common/signed_payloads.rs"]
mod signed_payloads;

use std::collections::{BTreeSet, HashMap};

use proto::action::SignedAction;
use proto::command::{Auth, CommandKind, Direct, NonceRule, Route};
use proto::freshness::{admit, Admitted, NonceLog, Persistence, FRESHNESS_WINDOW_MS};
use proto::link::{RefusalReason, RefusedCommand};

fn signed(kind: CommandKind) -> Option<(&'static str, NonceRule)> {
    match kind.spec().auth {
        Auth::Signed { action, nonce } => Some((action, nonce)),
        Auth::Session => None,
    }
}

fn parse(payload: &serde_json::Value) -> Result<SignedAction, proto::action::ActionError> {
    SignedAction::from_payload_str(&payload.to_string())
}

/// `ALL` is checked against `EVERY`, and `EVERY` against a `match` with no
/// catch-all arm that gives each variant its position in the list. A variant
/// added to the enum does not compile until it has an arm here, and `ALL` must
/// equal `EVERY` as a set and in length. A kind dropped from `ALL` fails the
/// set comparison, whatever its declared length was changed to.
///
/// Stable Rust cannot enumerate an enum's variants without a list, so an arm
/// added with a position but no entry in `EVERY` is not caught at run time.
/// The arm and the list sit together so that adding one without the other is
/// a visible omission in one diff.
#[test]
fn all_lists_every_kind_once() {
    const EVERY: [CommandKind; 30] = [
        CommandKind::DictateBegin,
        CommandKind::Stop,
        CommandKind::ApprovalResponse,
        CommandKind::Launch,
        CommandKind::Resume,
        CommandKind::Forget,
        CommandKind::ForgetMany,
        CommandKind::CancelNative,
        CommandKind::DeployResponse,
        CommandKind::DeployEnroll,
        CommandKind::Preview,
        CommandKind::Compact,
        CommandKind::SetHarnessModel,
        CommandKind::RevokeDevice,
        CommandKind::UsageLimits,
        CommandKind::LaunchModels,
        CommandKind::OpenApp,
        CommandKind::RootResponse,
        CommandKind::Chat,
        CommandKind::Browse,
        CommandKind::Read,
        CommandKind::FoundTranscript,
        CommandKind::ResolvePaths,
        CommandKind::FinishedChildren,
        CommandKind::CloseApp,
        CommandKind::ListDevices,
        CommandKind::RenameDevice,
        CommandKind::Notify,
        CommandKind::DeployCommit,
        CommandKind::WriteFile,
    ];
    fn position(kind: CommandKind) -> usize {
        match kind {
            CommandKind::DictateBegin => 0,
            CommandKind::Stop => 1,
            CommandKind::ApprovalResponse => 2,
            CommandKind::Launch => 3,
            CommandKind::Resume => 4,
            CommandKind::Forget => 5,
            CommandKind::ForgetMany => 6,
            CommandKind::CancelNative => 7,
            CommandKind::DeployResponse => 8,
            CommandKind::DeployEnroll => 9,
            CommandKind::Preview => 10,
            CommandKind::Compact => 11,
            CommandKind::SetHarnessModel => 12,
            CommandKind::RevokeDevice => 13,
            CommandKind::UsageLimits => 14,
            CommandKind::LaunchModels => 15,
            CommandKind::OpenApp => 16,
            CommandKind::RootResponse => 17,
            CommandKind::Chat => 18,
            CommandKind::Browse => 19,
            CommandKind::Read => 20,
            CommandKind::FoundTranscript => 21,
            CommandKind::ResolvePaths => 22,
            CommandKind::FinishedChildren => 23,
            CommandKind::CloseApp => 24,
            CommandKind::ListDevices => 25,
            CommandKind::RenameDevice => 26,
            CommandKind::Notify => 27,
            CommandKind::DeployCommit => 28,
            CommandKind::WriteFile => 29,
        }
    }
    for (i, kind) in EVERY.into_iter().enumerate() {
        assert_eq!(position(kind), i, "{kind:?} is not where its arm says");
    }
    let every: BTreeSet<CommandKind> = EVERY.into_iter().collect();
    let all: BTreeSet<CommandKind> = CommandKind::ALL.into_iter().collect();
    assert_eq!(
        every.difference(&all).collect::<Vec<_>>(),
        Vec::<&CommandKind>::new(),
        "missing from CommandKind::ALL"
    );
    assert_eq!(all, every);
    assert_eq!(
        CommandKind::ALL.len(),
        EVERY.len(),
        "a kind is listed twice"
    );
    let unique: BTreeSet<_> = CommandKind::ALL.iter().map(|k| k.as_wire()).collect();
    assert_eq!(
        unique.len(),
        CommandKind::ALL.len(),
        "a kind is listed twice"
    );
}

#[test]
fn every_kind_round_trips_its_wire_word() {
    for kind in CommandKind::ALL {
        assert_eq!(CommandKind::from_wire(kind.as_wire()), Some(kind));
    }
    assert_eq!(CommandKind::from_wire("subscribe"), None);
    assert_eq!(CommandKind::from_wire("deploy"), None);
    assert_eq!(CommandKind::from_wire(""), None);
}

/// Each kind that also has a named wire constant uses the same word.
#[test]
fn the_wire_words_match_the_named_constants() {
    for (kind, word) in [
        (CommandKind::DeployResponse, proto::update::DEPLOY_RESPONSE),
        (CommandKind::DeployCommit, proto::update::DEPLOY_COMMIT),
        (
            CommandKind::FoundTranscript,
            proto::payload::FOUND_TRANSCRIPT,
        ),
        (CommandKind::LaunchModels, proto::payload::LAUNCH_MODELS),
        (CommandKind::WriteFile, proto::payload::WRITE_FILE),
        (CommandKind::UsageLimits, proto::payload::USAGE_LIMITS),
        (CommandKind::CloseApp, proto::payload::CLOSE_APP),
        (CommandKind::RenameDevice, proto::payload::RENAME_DEVICE),
        (CommandKind::ResolvePaths, proto::payload::RESOLVE_PATHS),
        (
            CommandKind::FinishedChildren,
            proto::payload::FINISHED_CHILDREN,
        ),
    ] {
        assert_eq!(kind.as_wire(), word);
    }
}

/// No two kinds share an action word, so no payload signed for one kind
/// passes the re-kinding check under another. The test checks `accepts` over
/// every pair, not only the words, because the daemons call `accepts`.
#[test]
fn the_action_words_are_injective() {
    let mut seen: HashMap<&str, CommandKind> = HashMap::new();
    for kind in CommandKind::ALL {
        if let Some((action, _)) = signed(kind) {
            if let Some(other) = seen.insert(action, kind) {
                panic!("{kind:?} and {other:?} both take the action word {action:?}");
            }
        }
    }
    for carrier in CommandKind::ALL {
        let Some((action, _)) = signed(carrier) else {
            continue;
        };
        let payload = parse(&signed_payloads::minimal(action)).expect("minimal parses");
        for kind in CommandKind::ALL {
            assert_eq!(
                kind.accepts(&payload),
                kind == carrier,
                "{kind:?} on a payload signed as {action:?}"
            );
        }
    }
}

/// `deploy_response` is the one kind whose action word differs from its wire
/// word. The word `deploy_response` is fixed on the `update` channel, and the
/// deploy key signs the action `deploy`.
#[test]
fn the_action_word_is_the_kind_except_for_deploy_response() {
    for kind in CommandKind::ALL {
        let Some((action, _)) = signed(kind) else {
            continue;
        };
        let expected = match kind {
            CommandKind::DeployResponse => "deploy",
            other => other.as_wire(),
        };
        assert_eq!(action, expected, "{kind:?}");
    }
}

#[test]
fn every_signed_kind_names_an_action_this_server_has() {
    for kind in CommandKind::ALL {
        let Some((action, _)) = signed(kind) else {
            continue;
        };
        let err = SignedAction::from_payload_str(&format!("{{\"action\":\"{action}\"}}"))
            .expect_err("a bare action word is missing its fields");
        assert_ne!(
            err.reason(),
            RefusalReason::UnknownAction,
            "{kind:?}'s action {action:?} is not one SignedAction has"
        );
    }
}

/// `SIGNED_ACTION_WORDS` is a hand copy used by test targets in three crates.
/// This test fails when it and the table differ in either direction.
#[test]
fn the_shared_signed_action_words_are_the_tables() {
    let table: BTreeSet<&str> = CommandKind::ALL
        .iter()
        .filter_map(|k| signed(*k).map(|(action, _)| action))
        .collect();
    let shared: BTreeSet<&str> = signed_payloads::SIGNED_ACTION_WORDS.into_iter().collect();
    assert_eq!(shared, table);
    assert_eq!(shared.len(), signed_payloads::SIGNED_ACTION_WORDS.len());
}

#[test]
fn every_signed_kind_has_a_refusal_word() {
    for kind in CommandKind::ALL {
        let refused_as = kind.spec().refused_as;
        match signed(kind) {
            Some(_) => assert_eq!(
                refused_as.map(|r| r.as_wire()),
                Some(kind.as_wire()),
                "{kind:?} is refused under another word"
            ),
            None => {
                let expected = match kind {
                    CommandKind::Chat => Some(RefusedCommand::Chat),
                    CommandKind::Notify => Some(RefusedCommand::Notify),
                    _ => None,
                };
                assert_eq!(refused_as, expected, "{kind:?}");
            }
        }
    }
}

#[test]
fn only_preview_has_an_optional_nonce() {
    for kind in CommandKind::ALL {
        if let Some((_, nonce)) = signed(kind) {
            let optional = nonce == NonceRule::Optional;
            assert_eq!(optional, kind == CommandKind::Preview, "{kind:?}");
        }
    }
}

/// `admit` refuses an empty required nonce for any struct, and the parse
/// refuses it as well, so the two checks agree for every kind.
#[test]
fn every_required_nonce_kind_refuses_an_empty_nonce_at_parse() {
    for kind in CommandKind::ALL {
        let Some((action, NonceRule::Required)) = signed(kind) else {
            continue;
        };
        let payload = signed_payloads::minimal(action);
        parse(&payload).unwrap_or_else(|e| panic!("the minimal {action} did not parse: {e}"));
        let mut empty = payload;
        empty["nonce"] = serde_json::json!("");
        let err = parse(&empty).expect_err(&format!("{action} parsed with an empty nonce"));
        assert_eq!(err.reason(), RefusalReason::Malformed, "{action}");
    }
}

#[test]
fn the_width_bound_covers_exactly_read_found_transcript_resolve_paths_and_finished_children() {
    let bounded: BTreeSet<&str> = CommandKind::ALL
        .iter()
        .filter(|k| k.spec().bounds_nonce_width())
        .map(|k| k.as_wire())
        .collect();
    let expected: BTreeSet<&str> = [
        "read",
        "found_transcript",
        "resolve_paths",
        "finished_children",
    ]
    .into_iter()
    .collect();
    assert_eq!(bounded, expected);
}

/// The kinds whose answer goes directly to the asking connection, and how
/// each answer is matched to it. A kind missing here has its answer delivered
/// to the device's newest connection instead.
#[test]
fn the_direct_answers_are_routed_as_today() {
    let by_nonce: BTreeSet<&str> = CommandKind::ALL
        .iter()
        .filter(|k| k.spec().direct == Some(Direct::ByNonce))
        .map(|k| k.as_wire())
        .collect();
    let expected: BTreeSet<&str> = [
        "read",
        "found_transcript",
        "resolve_paths",
        "finished_children",
        "preview",
        "launch_models",
        "open_app",
        "write_file",
    ]
    .into_iter()
    .collect();
    assert_eq!(by_nonce, expected);
    let to_waiters: Vec<_> = CommandKind::ALL
        .into_iter()
        .filter(|k| k.spec().direct == Some(Direct::ToUsageWaiters))
        .collect();
    assert_eq!(to_waiters, [CommandKind::UsageLimits]);
}

/// A deploy, an enrolment, a root approval and a revoke never reach the
/// control plane, and only the kinds that go there are forwarded to it.
#[test]
fn the_updater_and_revoke_paths_never_reach_the_control_plane() {
    for kind in CommandKind::ALL {
        let expected = match kind {
            CommandKind::DeployResponse
            | CommandKind::DeployEnroll
            | CommandKind::RootResponse
            | CommandKind::DeployCommit => Route::Updater,
            CommandKind::RevokeDevice => Route::WgHelper,
            CommandKind::DictateBegin => Route::Dictation,
            CommandKind::OpenApp => Route::AppOpen,
            CommandKind::CloseApp => Route::AppClose,
            CommandKind::ListDevices | CommandKind::RenameDevice | CommandKind::Notify => {
                Route::Tunneld
            }
            _ => Route::ControlPlane,
        };
        assert_eq!(kind.spec().route, expected, "{kind:?}");
    }
}

// ---------------------------------------------------------------------------
// `admit` checks freshness and spends the nonce, in one order, for both
// daemons.

const DEVICE: &str = "dev-a1";

fn log_in(dir: &tempfile::TempDir) -> NonceLog {
    NonceLog::open(&dir.path().join("nonces.jsonl"), FRESHNESS_WINDOW_MS).expect("open log")
}

/// A `stop` whose nonce is set after parsing, bypassing the parse's nonce
/// check, so the tests show that `admit` refuses an empty required nonce even
/// for a struct without the attribute.
fn stop_with(nonce: &str, issued_at: u64) -> SignedAction {
    let mut payload = signed_payloads::minimal("stop");
    payload["nonce"] = serde_json::json!("n-placeholder");
    payload["issued_at"] = serde_json::json!(issued_at);
    let SignedAction::Stop(mut stop) = parse(&payload).expect("a stop") else {
        panic!("parsed as the wrong action");
    };
    stop.nonce = nonce.to_string();
    SignedAction::Stop(stop)
}

fn preview_with(nonce: Option<&str>, issued_at: u64) -> SignedAction {
    let mut payload = signed_payloads::minimal("preview");
    match nonce {
        Some(n) => payload["nonce"] = serde_json::json!(n),
        None => {
            payload.as_object_mut().unwrap().remove("nonce");
        }
    }
    payload["issued_at"] = serde_json::json!(issued_at);
    parse(&payload).expect("a preview")
}

#[test]
fn admit_refuses_a_required_empty_nonce_as_malformed_and_spends_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let log = log_in(&dir);
    let now = proto::frame::now_ms();
    let empty = stop_with("", now);
    assert_eq!(
        admit(NonceRule::Required, DEVICE, &empty, &log, now),
        Err(RefusalReason::Malformed)
    );
    assert_eq!(
        admit(NonceRule::Required, DEVICE, &empty, &log, now),
        Err(RefusalReason::Malformed),
        "the second refusal is still malformed, not replayed"
    );
    // Nothing reached the log: the file does not exist, and the empty nonce
    // was not recorded, so it is not later refused as a replay.
    assert!(!dir.path().join("nonces.jsonl").exists());
    assert_eq!(log.note(DEVICE, "", now), Ok(Persistence::Durable));
}

#[test]
fn admit_refuses_stale_before_spending() {
    let dir = tempfile::tempdir().unwrap();
    let log = log_in(&dir);
    let now = proto::frame::now_ms();
    let stale = stop_with("n-again", now - 2 * FRESHNESS_WINDOW_MS);
    assert_eq!(
        admit(NonceRule::Required, DEVICE, &stale, &log, now),
        Err(RefusalReason::Stale)
    );
    let fresh = stop_with("n-again", now);
    assert_eq!(
        admit(NonceRule::Required, DEVICE, &fresh, &log, now),
        Ok(Admitted::Spent(Persistence::Durable)),
        "the stale refusal burned the nonce"
    );
}

#[test]
fn admit_refuses_a_replay() {
    let dir = tempfile::tempdir().unwrap();
    let log = log_in(&dir);
    let now = proto::frame::now_ms();
    let stop = stop_with("n-once", now);
    assert_eq!(
        admit(NonceRule::Required, DEVICE, &stop, &log, now),
        Ok(Admitted::Spent(Persistence::Durable))
    );
    assert_eq!(
        admit(NonceRule::Required, DEVICE, &stop, &log, now),
        Err(RefusalReason::Replayed)
    );
    // Nonces are spent per device across command kinds, so a preview with the
    // same nonce from the same device is a replay.
    let preview = preview_with(Some("n-once"), now);
    assert_eq!(
        admit(NonceRule::Optional, DEVICE, &preview, &log, now),
        Err(RefusalReason::Replayed)
    );
    // A second log opened over the same file still refuses it.
    drop(log);
    let reopened = log_in(&dir);
    assert_eq!(
        admit(NonceRule::Required, DEVICE, &stop, &reopened, now),
        Err(RefusalReason::Replayed)
    );
}

#[test]
fn an_optional_empty_nonce_is_admitted_spending_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let log = log_in(&dir);
    let now = proto::frame::now_ms();
    for preview in [preview_with(None, now), preview_with(Some(""), now)] {
        for _ in 0..2 {
            assert_eq!(
                admit(NonceRule::Optional, DEVICE, &preview, &log, now),
                Ok(Admitted::NothingSpent)
            );
        }
    }
    // An optional nonce does not skip the freshness check.
    let stale = preview_with(None, now - 2 * FRESHNESS_WINDOW_MS);
    assert_eq!(
        admit(NonceRule::Optional, DEVICE, &stale, &log, now),
        Err(RefusalReason::Stale)
    );
}

/// A failure to write the note does not refuse the command. `admit` accepts
/// it, keeps the nonce in memory so it is single-use until the daemon
/// restarts, and returns the write error to the caller.
#[test]
fn admit_admits_when_the_log_cannot_be_written() {
    let dir = tempfile::tempdir().unwrap();
    let log = log_in(&dir);
    // A directory at the log file's path makes the atomic replace fail after
    // the note is recorded in memory.
    std::fs::create_dir(dir.path().join("nonces.jsonl")).unwrap();
    let now = proto::frame::now_ms();
    let stop = stop_with("n-unwritten", now);
    assert!(
        matches!(
            admit(NonceRule::Required, DEVICE, &stop, &log, now),
            Ok(Admitted::Spent(Persistence::InMemoryOnly(_)))
        ),
        "a failed write refused the command or claimed it durable"
    );
    assert_eq!(
        admit(NonceRule::Required, DEVICE, &stop, &log, now),
        Err(RefusalReason::Replayed),
        "the in-memory note still refuses a replay"
    );
}

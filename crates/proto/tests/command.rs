//! The command table: one place that says what each phone command is.
//!
//! Every test here walks [`CommandKind::ALL`] rather than a list of its own, so
//! a kind added to the table is held to every rule the moment it exists. The
//! one hand list is the closed-list pin below, and it is a `match`, so a
//! variant added to the enum and not to `ALL` fails it to compile.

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

/// `ALL` is checked against a second list written out here, and that list
/// against a `match` with no catch-all arm that gives each variant its
/// position in it. A variant added to the enum does not compile until it has
/// an arm here, beside the list its arm indexes into, and `ALL` must equal
/// that list as a set and in length. A kind dropped from `ALL` fails the set
/// comparison, whatever its length was edited to.
///
/// The limit, stated: stable Rust cannot enumerate an enum's variants without
/// a list, so an arm added with a position and no entry in `EVERY` is not
/// caught at run time. The arm and the list sit together so that adding one
/// without the other is a visible omission in one diff.
#[test]
fn all_lists_every_kind_once() {
    const EVERY: [CommandKind; 29] = [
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

/// The frame kinds the wire already names by constant are the same words.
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
/// passes the re-kinding check under another. Asked of `accepts` across every
/// pair, not only of the words, because `accepts` is what the daemons call.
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

/// The one kind whose action word is not its own wire word, and why it is
/// not: `deploy_response` is fixed vocabulary on the `update` channel and the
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

/// The shared helper's list is a hand copy for the test targets of three
/// crates; this keeps it the table's list, in both directions.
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

/// `admit` refuses an empty required nonce whatever the struct says, and the
/// parse refuses it too, so the two never disagree about a kind.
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

/// Today's direct answers and how each finds its asker. A kind missing here
/// has its answer delivered to the device's newest connection instead.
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
// `admit`: freshness and spend, in one order, for both daemons.

const DEVICE: &str = "dev-a1";

fn log_in(dir: &tempfile::TempDir) -> NonceLog {
    NonceLog::open(&dir.path().join("nonces.jsonl"), FRESHNESS_WINDOW_MS).expect("open log")
}

/// A `stop` built without the parse's own nonce check, so `admit` is shown to
/// refuse an empty required nonce even for a struct that lacks the attribute.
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
    // Nothing reached the log: the file was never written, and an empty nonce
    // was never noted to be refused later as a replay.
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
    // Spent per device, across command kinds: a preview carrying the same
    // nonce from the same device is the same spend.
    let preview = preview_with(Some("n-once"), now);
    assert_eq!(
        admit(NonceRule::Optional, DEVICE, &preview, &log, now),
        Err(RefusalReason::Replayed)
    );
    // And across a restart: a second log over the same file remembers it.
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
    // Still judged for freshness first.
    let stale = preview_with(None, now - 2 * FRESHNESS_WINDOW_MS);
    assert_eq!(
        admit(NonceRule::Optional, DEVICE, &stale, &log, now),
        Err(RefusalReason::Stale)
    );
}

/// A note that cannot be written is not a refusal: the command is admitted,
/// single-use until the daemon restarts, and the caller is told why.
#[test]
fn admit_admits_when_the_log_cannot_be_written() {
    let dir = tempfile::tempdir().unwrap();
    let log = log_in(&dir);
    // A directory where the log file would be published makes the atomic
    // replace fail after the note is taken in memory.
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

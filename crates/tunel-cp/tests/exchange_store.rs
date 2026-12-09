use proto::frame::{Frame, PROTO_V};
use tunel_cp::exchange::{
    CoordinatorPrincipal, ExchangeMetadata, ExchangeRegistry, ExchangeRegistryLimits,
    ReplyPrincipal,
};
use tunel_cp::testing::{coordinator_principal_for_test, independent_reply_principal_for_test};

fn coordinator(model_id: &str) -> CoordinatorPrincipal {
    coordinator_principal_for_test(model_id, true).unwrap()
}

fn independent(model_id: &str) -> ReplyPrincipal {
    independent_reply_principal_for_test(model_id).unwrap()
}

#[test]
fn coordinator_capability_and_participants_are_bound_durably() {
    let temp = tempfile::tempdir().unwrap();
    let store_dir = temp.path().join("store");

    assert!(coordinator_principal_for_test("ordinary", false).is_err());
    let coordinator = coordinator("coordinator");
    let recipient = independent("recipient");

    let mut exchanges = ExchangeRegistry::open(&store_dir).unwrap();
    let metadata: ExchangeMetadata = exchanges
        .begin_coordinator_exchange(&coordinator, "recipient", recipient.clone())
        .unwrap();
    assert_eq!(metadata.coordinator_id, "coordinator");
    assert_eq!(metadata.recipient_id, "recipient");

    drop(exchanges);
    let exchanges = ExchangeRegistry::open(&store_dir).unwrap();
    assert_eq!(
        exchanges.get(&metadata.exchange_id).unwrap(),
        Some(metadata.clone())
    );
    assert_eq!(
        exchanges
            .authorize_reply(&metadata.exchange_id, &recipient)
            .unwrap(),
        metadata
    );
}

#[test]
fn an_independent_principal_is_stored_in_the_encoding_existing_files_carry() {
    let temp = tempfile::tempdir().unwrap();
    let store_dir = temp.path().join("store");
    let mut exchanges = ExchangeRegistry::open(&store_dir).unwrap();
    exchanges
        .begin_coordinator_exchange(&coordinator("coordinator"), "worker", independent("worker"))
        .unwrap();
    drop(exchanges);

    let file: serde_json::Value = serde_json::from_slice(
        &std::fs::read(ExchangeRegistry::path_under_store(&store_dir)).unwrap(),
    )
    .unwrap();
    assert_eq!(
        file["bindings"][0]["reply_principal"],
        serde_json::json!({"kind": "independent", "native": {"model_id": "worker"}})
    );
}

#[test]
fn a_file_in_the_existing_independent_format_loads_and_authorizes_its_recipient() {
    let temp = tempfile::tempdir().unwrap();
    let store_dir = temp.path().join("store");
    let path = ExchangeRegistry::path_under_store(&store_dir);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        r#"{"version":1,"bindings":[{"exchange_id":"exchange-1","coordinator_id":"coordinator","recipient_id":"worker","message_id":null,"reply_principal":{"kind":"independent","native":{"model_id":"worker"}}}],"forgotten_participants":[]}"#,
    )
    .unwrap();

    let exchanges = ExchangeRegistry::open(&store_dir).unwrap();
    let metadata = exchanges
        .authorize_reply("exchange-1", &independent("worker"))
        .unwrap();
    assert_eq!(metadata.coordinator_id, "coordinator");
    assert!(exchanges
        .authorize_reply("exchange-1", &independent("other"))
        .is_err());
}

#[test]
fn only_the_bound_recipient_can_reply_to_an_exchange() {
    let temp = tempfile::tempdir().unwrap();
    let coordinator = coordinator("coordinator");
    let recipient = independent("recipient");
    let mut exchanges = ExchangeRegistry::open(&temp.path().join("store")).unwrap();
    let metadata = exchanges
        .begin_coordinator_exchange(&coordinator, "recipient", recipient.clone())
        .unwrap();

    assert!(exchanges
        .authorize_reply(&metadata.exchange_id, &recipient)
        .is_ok());
    assert!(exchanges
        .authorize_reply(&metadata.exchange_id, &independent("coordinator"))
        .is_err());
    assert!(exchanges
        .authorize_reply(&metadata.exchange_id, &independent("unrelated"))
        .is_err());
}

#[test]
fn forgetting_either_participant_invalidates_its_exchange() {
    let temp = tempfile::tempdir().unwrap();
    let store_dir = temp.path().join("store");
    let mut exchanges = ExchangeRegistry::open(&store_dir).unwrap();
    let coordinator_one = coordinator("coordinator-one");
    let coordinator_two = coordinator("coordinator-two");
    let recipient_one = independent("recipient-one");
    let first = exchanges
        .begin_coordinator_exchange(&coordinator_one, "recipient-one", recipient_one.clone())
        .unwrap();
    let second = exchanges
        .begin_coordinator_exchange(
            &coordinator_two,
            "recipient-two",
            independent("recipient-two"),
        )
        .unwrap();

    assert_eq!(exchanges.forget_participant("recipient-one").unwrap(), 1);
    assert_eq!(exchanges.forget_participant("coordinator-two").unwrap(), 1);
    assert_eq!(exchanges.get(&first.exchange_id).unwrap(), None);
    assert_eq!(exchanges.get(&second.exchange_id).unwrap(), None);
    assert!(exchanges
        .authorize_reply(&first.exchange_id, &recipient_one)
        .is_err());
    assert!(exchanges
        .begin_coordinator_exchange(
            &coordinator_one,
            "recipient-one",
            independent("recipient-one"),
        )
        .is_err());
    assert!(exchanges
        .begin_coordinator_exchange(
            &coordinator_two,
            "recipient-three",
            independent("recipient-three"),
        )
        .is_err());

    drop(exchanges);
    let exchanges = ExchangeRegistry::open(&store_dir).unwrap();
    assert_eq!(exchanges.get(&first.exchange_id).unwrap(), None);
    assert_eq!(exchanges.get(&second.exchange_id).unwrap(), None);
}

#[test]
fn exchange_binding_survives_trace_eviction_and_reload() {
    let temp = tempfile::tempdir().unwrap();
    let store_dir = temp.path().join("store");
    let coordinator = coordinator("coordinator");
    let recipient = independent("recipient");
    let mut exchanges = ExchangeRegistry::open(&store_dir).unwrap();
    let metadata = exchanges
        .begin_coordinator_exchange(&coordinator, "recipient", recipient)
        .unwrap();
    drop(exchanges);

    let traces = tunel_cp::store::TraceStore::open(&store_dir, 128).unwrap();
    for text in ["evicted-coordinator-history", "newest-history"] {
        traces
            .append(Frame {
                v: PROTO_V,
                channel: "control".into(),
                model_id: None,
                seq: 0,
                ts: 1,
                kind: "trace".into(),
                content_type: "application/json".into(),
                body: Some(serde_json::json!({ "text": text, "padding": "x".repeat(512) })),
                blob_ref: None,
                part: None,
                parts: None,
            })
            .unwrap();
    }
    traces.close();
    let remaining = traces.range("control", 0, u64::MAX).unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(
        remaining[0].body.as_ref().unwrap()["text"],
        "newest-history"
    );
    drop(traces);

    let exchanges = ExchangeRegistry::open(&store_dir).unwrap();
    assert_eq!(
        exchanges.get(&metadata.exchange_id).unwrap(),
        Some(metadata)
    );
}

#[test]
fn malformed_or_ambiguous_exchange_history_fails_closed_on_load() {
    let temp = tempfile::tempdir().unwrap();
    let store_dir = temp.path().join("store");
    let coordinator = coordinator("coordinator");
    let mut exchanges = ExchangeRegistry::open(&store_dir).unwrap();
    exchanges
        .begin_coordinator_exchange(&coordinator, "recipient", independent("recipient"))
        .unwrap();
    drop(exchanges);
    let path = ExchangeRegistry::path_under_store(&store_dir);
    let valid_file = std::fs::read(&path).unwrap();

    let mut unknown = serde_json::from_slice::<serde_json::Value>(&valid_file).unwrap();
    unknown["unexpected"] = serde_json::Value::Bool(true);
    std::fs::write(&path, serde_json::to_vec(&unknown).unwrap()).unwrap();
    assert!(ExchangeRegistry::open(&store_dir).is_err());

    let mut duplicate = serde_json::from_slice::<serde_json::Value>(&valid_file).unwrap();
    let first = duplicate["bindings"][0].clone();
    duplicate["bindings"].as_array_mut().unwrap().push(first);
    std::fs::write(&path, serde_json::to_vec(&duplicate).unwrap()).unwrap();
    assert!(ExchangeRegistry::open(&store_dir).is_err());

    let mut missing_tombstone_field =
        serde_json::from_slice::<serde_json::Value>(&valid_file).unwrap();
    missing_tombstone_field
        .as_object_mut()
        .unwrap()
        .remove("forgotten_participants");
    std::fs::write(&path, serde_json::to_vec(&missing_tombstone_field).unwrap()).unwrap();
    assert!(ExchangeRegistry::open(&store_dir).is_err());

    // A principal of the removed native kind, complete and valid as the old
    // writer stored it, is refused rather than skipped.
    let mut native = serde_json::from_slice::<serde_json::Value>(&valid_file).unwrap();
    native["bindings"][0]["reply_principal"] = serde_json::json!({
        "kind": "native",
        "native": {
            "model_id": "recipient",
            "owner_id": "execution-owner",
            "owner_epoch": "owner-epoch-4",
            "native_agent_id": "native-agent-9",
            "run_generation": "run-generation-2",
            "tool_origin": {
                "version": 1,
                "model_id": "recipient",
                "owner_id": "execution-owner",
                "owner_epoch": "owner-epoch-4",
                "native_agent_id": "native-agent-9",
                "run_generation": "run-generation-2"
            }
        }
    });
    std::fs::write(&path, serde_json::to_vec(&native).unwrap()).unwrap();
    assert!(ExchangeRegistry::open(&store_dir).is_err());
}

#[test]
fn oversized_exchange_file_is_rejected_before_json_decode() {
    let temp = tempfile::tempdir().unwrap();
    let store_dir = temp.path().join("store");
    let path = ExchangeRegistry::path_under_store(&store_dir);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"not-json-but-deliberately-too-large").unwrap();
    let error = tunel_cp::testing::open_exchange_registry_with_limits(
        &store_dir,
        ExchangeRegistryLimits {
            max_bytes: 8,
            max_bindings: 4,
            max_tombstones: 4,
        },
    )
    .err()
    .expect("oversized file must be rejected");
    assert!(error.to_string().contains("byte limit"));
    assert!(!format!("{error:#}").contains("decode coordinator exchange registry"));
}

#[test]
fn binding_and_tombstone_limits_reject_replacements_without_growth() {
    let temp = tempfile::tempdir().unwrap();
    let store_dir = temp.path().join("store");
    let limits = ExchangeRegistryLimits {
        max_bytes: 1024 * 1024,
        max_bindings: 1,
        max_tombstones: 1,
    };
    let mut exchanges =
        tunel_cp::testing::open_exchange_registry_with_limits(&store_dir, limits).unwrap();
    exchanges
        .begin_coordinator_exchange(
            &coordinator("coordinator-one"),
            "recipient-one",
            independent("recipient-one"),
        )
        .unwrap();
    let before = std::fs::read(ExchangeRegistry::path_under_store(&store_dir)).unwrap();
    assert!(exchanges
        .begin_coordinator_exchange(
            &coordinator("coordinator-two"),
            "recipient-two",
            independent("recipient-two"),
        )
        .unwrap_err()
        .to_string()
        .contains("limit"));
    assert_eq!(
        std::fs::read(ExchangeRegistry::path_under_store(&store_dir)).unwrap(),
        before
    );
    exchanges.forget_participant("forgotten-one").unwrap();
    assert!(exchanges.forget_participant("forgotten-two").is_err());
}

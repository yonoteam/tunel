use serde_json::json;
use tunel_cp::adapter::{McpRequest, McpResponse};
use tunel_cp::mcp;

#[test]
fn request_access_is_a_closed_owner_scoped_mcp_request() {
    let expected = McpRequest::RequestAccess {
        path: "../shared".into(),
        reason: "Run the generated test harness".into(),
    };
    assert_eq!(
        serde_json::from_value::<McpRequest>(json!({
            "request_access": {
                "path": "../shared",
                "reason": "Run the generated test harness"
            }
        }))
        .unwrap(),
        expected
    );
    assert!(serde_json::from_value::<McpRequest>(json!({
        "request_access": {
            "path": "../shared",
            "reason": "Run the generated test harness",
            "model_id": "forged-owner"
        }
    }))
    .is_err());
    assert_eq!(
        mcp::decode_tool_call(
            "request_access",
            json!({"path":"../shared","reason":"Run the generated test harness"})
        )
        .unwrap(),
        expected
    );
}

#[test]
fn request_access_returns_an_operation_id_without_waiting_for_the_phone() {
    let response = McpResponse::Pending {
        operation_id: "grant-operation-1".into(),
    };
    assert_eq!(
        serde_json::to_value(response).unwrap(),
        json!({"status":"pending","operation_id":"grant-operation-1"})
    );
}

#[test]
fn request_access_synchronous_outcomes_have_closed_success_types() {
    use tunel_cp::adapter::RequestAccessRefusalReason;

    let already = McpResponse::AlreadyAuthorized {
        detail: "requested path is already writable".into(),
    };
    let refused = McpResponse::Refused {
        reason: RequestAccessRefusalReason::PermanentExclusion,
        detail: "path is permanently excluded".into(),
    };
    assert_eq!(
        serde_json::to_value(already).unwrap(),
        json!({"status":"already_authorized","detail":"requested path is already writable"})
    );
    assert_eq!(
        serde_json::to_value(refused).unwrap(),
        json!({"status":"refused","reason":"permanent_exclusion","detail":"path is permanently excluded"})
    );
    assert!(serde_json::from_value::<McpResponse>(json!({
        "status":"refused","reason":"invented","detail":"no"
    }))
    .is_err());
}

#[test]
fn request_access_reason_limit_has_an_exact_byte_boundary() {
    assert!(tunel_cp::adapter::valid_request_access_reason(
        &"r".repeat(tunel_cp::adapter::REQUEST_ACCESS_REASON_MAX_BYTES)
    ));
    assert!(!tunel_cp::adapter::valid_request_access_reason(
        &"r".repeat(tunel_cp::adapter::REQUEST_ACCESS_REASON_MAX_BYTES + 1)
    ));
    assert!(!tunel_cp::adapter::valid_request_access_reason(" \t "));
}

#[test]
fn request_access_tool_advertises_only_its_path_and_reason() {
    let tool = mcp::tool_definitions()
        .into_iter()
        .find(|tool| tool["name"] == "request_access")
        .expect("the resident tool surface includes request_access");
    assert_eq!(tool["inputSchema"]["required"], json!(["path", "reason"]));
    assert_eq!(tool["inputSchema"]["additionalProperties"], false);
    assert!(tool["inputSchema"]["properties"].get("model_id").is_none());
}

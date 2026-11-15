//! Guards the reviewed boundary between harness permission approvals and the
//! deferred resident-spawn design.

const OBSOLETE_ROUTES: &[(&str, &[&str])] = &[
    (
        "pending.rs",
        &["pub enum PendingTarget", "Spawn { operation_id: String }"],
    ),
    ("approval.rs", &["pub fn spawn_approval_request"]),
    (
        "daemon/approvals.rs",
        &[
            "use crate::pending::PendingTarget;",
            "use crate::spawn::{SpawnDecision, SpawnRequest, SpawnResult, SpawnState, SpawnStore};",
            "on_spawn_approval_requested",
            "resolve_spawn_approval",
            "sweep_spawn_approvals",
            "PendingTarget::Spawn",
            "SpawnState::AwaitingApproval",
            "spawn_approval_request(&operation)",
            "mark_approval_projected",
        ],
    ),
];

fn obsolete_routes(sources: &[(&str, &str)]) -> Vec<String> {
    let mut found = Vec::new();
    for (file, source) in sources {
        if let Some((_, routes)) = OBSOLETE_ROUTES.iter().find(|(name, _)| name == file) {
            for route in *routes {
                if source.contains(route) {
                    found.push(format!("{file}: {route}"));
                }
            }
        }
    }
    found
}

// These route excerpts are copied from an earlier set of additions. Keeping
// this focused fixture here keeps the project's tests self-contained.
const ARCHIVED_PARTIAL_FIXTURE: &[(&str, &str)] = &[
    (
        "pending.rs",
        r#"#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "target", rename_all = "snake_case")]
pub enum PendingTarget {
    #[default]
    Harness,
    Spawn { operation_id: String },
}"#,
    ),
    (
        "approval.rs",
        r#"pub fn spawn_approval_request(operation: &SpawnRequest) -> ApprovalRequest {
    let input = serde_json::json!({
        "approval_summary": operation.prompt,
        "canonical_directory": operation.canonical_directory,
        "harness": operation.harness,
        "name": operation.name,
        "prompt_summary": operation.prompt,
    });"#,
    ),
    (
        "daemon/approvals.rs",
        r#"use crate::pending::PendingTarget;
use crate::spawn::{SpawnDecision, SpawnRequest, SpawnResult, SpawnState, SpawnStore};
pub(crate) fn on_spawn_approval_requested(
    &self,
    request: SpawnRequest,
) -> anyhow::Result<SpawnRequest> {
if let PendingTarget::Spawn { operation_id } = pending.target.clone() {
fn resolve_spawn_approval(
    &self,
    model_id: &str,
    request_id: &str,
    operation_id: &str,
    pending: PendingApproval,
    decision: Decision,
    record: serde_json::Value,
) -> Resolution {
SpawnState::AwaitingApproval;
fn sweep_spawn_approvals(&self) {
spawn_approval_request(&operation);
mark_approval_projected();"#,
    ),
];

#[test]
fn active_crate_has_no_spawn_approval_projection_routing_or_replay() {
    let findings = obsolete_routes(&[
        ("pending.rs", include_str!("../src/pending.rs")),
        ("approval.rs", include_str!("../src/approval.rs")),
        ("lib.rs", include_str!("../src/lib.rs")),
        (
            "daemon/approvals.rs",
            include_str!("../src/daemon/approvals.rs"),
        ),
    ]);
    assert!(
        findings.is_empty(),
        "obsolete approval-backed spawn routes are active: {findings:#?}"
    );
}

#[test]
fn guard_rejects_the_archived_partial_route_fixture() {
    let findings = obsolete_routes(ARCHIVED_PARTIAL_FIXTURE);
    assert_eq!(
        findings,
        [
            "pending.rs: pub enum PendingTarget",
            "pending.rs: Spawn { operation_id: String }",
            "approval.rs: pub fn spawn_approval_request",
            "daemon/approvals.rs: use crate::pending::PendingTarget;",
            "daemon/approvals.rs: use crate::spawn::{SpawnDecision, SpawnRequest, SpawnResult, SpawnState, SpawnStore};",
            "daemon/approvals.rs: on_spawn_approval_requested",
            "daemon/approvals.rs: resolve_spawn_approval",
            "daemon/approvals.rs: sweep_spawn_approvals",
            "daemon/approvals.rs: PendingTarget::Spawn",
            "daemon/approvals.rs: SpawnState::AwaitingApproval",
            "daemon/approvals.rs: spawn_approval_request(&operation)",
            "daemon/approvals.rs: mark_approval_projected",
        ],
        "the guard must flag the archived spawn approval routes"
    );
}

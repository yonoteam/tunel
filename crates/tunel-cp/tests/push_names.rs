use proto::link::CpToTun;
use tunel_cp::approval::{ApprovalCard, ApprovalRequest};
use tunel_cp::registry::{Registry, ResidentState};
use tunel_cp::testing::{
    collect, drain_marks_once, on_approval_requested, register_resident_with, CpBuilder,
};

#[test]
fn approval_and_confirmed_end_carry_the_resident_name() {
    let dir = tempfile::tempdir().unwrap();
    let builder = CpBuilder::new(dir.path());
    let cfg = builder.config();
    let listener = std::os::unix::net::UnixListener::bind(&cfg.tunnel_socket).unwrap();
    let cp = builder.bind();
    let link = collect(cp.clone(), listener);
    let model_id = "tunel-push-name";
    let name = "Garden";
    register_resident_with(&cfg.registry_path, model_id, ResidentState::Running, |r| {
        r.name = name.into();
    });
    on_approval_requested(
        &cp,
        model_id.into(),
        ApprovalRequest {
            request_id: "push-name".into(),
            tool_use_id: None,
            tool_name: "Bash".into(),
            display_name: "Bash".into(),
            description: None,
            reason: None,
            card: ApprovalCard::Permission {
                input: serde_json::json!({}),
            },
            suggestions: vec![],
            input: serde_json::json!({}),
        },
    )
    .unwrap();
    Registry::load_or_create(&cfg.registry_path)
        .unwrap()
        .apply(model_id, &tunel_cp::lifecycle::Event::KillConfirmed)
        .unwrap();
    drain_marks_once(&cp);
    let notifications: Vec<_> = link
        .sent()
        .into_iter()
        .filter_map(|message| {
            matches!(message, CpToTun::Notify { .. })
                .then(|| serde_json::to_value(message).unwrap())
        })
        .collect();
    assert_eq!(notifications.len(), 2);
    for (notification, kind) in notifications
        .iter()
        .zip(["approval_requested", "resident_exited"])
    {
        assert_eq!(notification["kind"], kind);
        assert_eq!(notification["model_id"], model_id);
        assert_eq!(notification["name"], name);
    }
}

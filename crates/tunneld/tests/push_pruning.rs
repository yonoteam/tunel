use tunneld::push::{should_drop_subscription, PushFailure, MAX_CONSECUTIVE_FAILURES};
use tunneld::registry::Registry;

/// The push service saying the endpoint is gone is unambiguous and immediate:
/// RFC 8030 defines 404 and 410 to mean the subscription no longer exists, and
/// keeping it only buys a failed send on every future notification.
#[test]
fn an_endpoint_the_service_says_is_gone_is_dropped_at_once() {
    assert!(should_drop_subscription(PushFailure::Gone, 1));
}

/// A rejected request is *not* proof the subscription is dead — the same 400
/// comes back when the daemon itself builds a bad message, and in that case
/// every subscription fails alike. Dropping on the first one would delete every
/// working subscription on the host at the first sender-side bug.
///
/// So a rejection has to repeat before it counts as the endpoint's fault.
#[test]
fn a_single_rejected_request_never_drops_a_subscription() {
    assert!(!should_drop_subscription(PushFailure::Rejected, 1));
    assert!(!should_drop_subscription(
        PushFailure::Rejected,
        MAX_CONSECUTIVE_FAILURES - 1
    ));
}

/// A rejection that keeps repeating for one endpoint while others succeed is
/// the endpoint's fault. This is the case observed live: a retired enrollment
/// whose subscription returned 400 on every notification, forever, beside one
/// that delivered.
#[test]
fn a_rejection_that_keeps_repeating_drops_the_subscription() {
    assert!(should_drop_subscription(
        PushFailure::Rejected,
        MAX_CONSECUTIVE_FAILURES
    ));
}

/// The push service being down, or slow, says nothing about the subscription.
/// Counting these would delete every subscription on the host during an outage
/// — the one time the operator most needs to be reachable.
#[test]
fn an_outage_never_drops_a_subscription() {
    assert!(!should_drop_subscription(
        PushFailure::Transient,
        MAX_CONSECUTIVE_FAILURES * 10
    ));
}

/// A send that fails has to be attributable to the device that owns it, or the
/// count above cannot be kept and the log cannot say which endpoint is at
/// fault. The live log said only that "a" push failed, beside a success that
/// logged nothing, which is what made a working push path look broken.
#[test]
fn subscriptions_are_returned_with_the_device_that_owns_them() {
    let dir = tempfile::tempdir().unwrap();
    let mut reg = Registry::load_or_create(&dir.path().join("registry.json")).unwrap();
    let id = enroll(&mut reg, 1);
    reg.set_push_subscription(&id, r#"{"endpoint":"https://web.push.apple.com/a"}"#)
        .unwrap();

    let subs = reg.push_targets();
    assert_eq!(subs.len(), 1);
    assert_eq!(
        subs[0].0, id,
        "the device id must come back with its own subscription"
    );
    assert!(subs[0].1.contains("web.push.apple.com/a"));
}

/// Dropping one device's subscription leaves every other device alone, and
/// survives a reload — a prune that only lived in memory would resurrect the
/// dead endpoint on the next restart.
#[test]
fn dropping_one_subscription_spares_the_others_and_persists() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    // Scoped: a `Registry` holds a cross-process lock on the file for its
    // whole life, so it has to be dropped before the reload below.
    let live = {
        let mut reg = Registry::load_or_create(&path).unwrap();
        let dead = enroll(&mut reg, 1);
        let live = enroll(&mut reg, 2);
        reg.set_push_subscription(&dead, r#"{"endpoint":"https://web.push.apple.com/dead"}"#)
            .unwrap();
        reg.set_push_subscription(&live, r#"{"endpoint":"https://web.push.apple.com/live"}"#)
            .unwrap();

        reg.clear_push_subscription(&dead).unwrap();
        live
    };

    let reloaded = Registry::load_or_create(&path).unwrap();
    let subs = reloaded.push_targets();
    assert_eq!(subs.len(), 1, "only the live subscription should remain");
    assert_eq!(subs[0].0, live);
}

/// The opt-ins are pruned to what the activity map still names, and that has
/// to reach the disk: a prune that only lived in memory would resurrect every
/// dead resident's alert on the next restart, and the sets exist precisely so
/// they survive one.
///
/// The other device is here so the prune cannot pass by simply clearing
/// everything: one device's opt-in for a live resident must be untouched.
#[test]
fn pruning_opt_ins_spares_what_is_still_running_and_persists() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    // Scoped: a `Registry` holds a cross-process lock on the file for its
    // whole life, so it has to be dropped before the reload below.
    let (a, b) = {
        let mut reg = Registry::load_or_create(&path).unwrap();
        let a = enroll(&mut reg, 1);
        let b = enroll(&mut reg, 2);
        reg.set_notify(&a, "gone", true).unwrap();
        reg.set_notify(&a, "live", true).unwrap();
        reg.set_notify(&b, "gone", true).unwrap();

        let still_here = ["live".to_string()].into_iter().collect();
        assert_eq!(reg.prune_notify(&still_here).unwrap(), 2);
        (a, b)
    };

    let reloaded = Registry::load_or_create(&path).unwrap();
    assert_eq!(
        reloaded.notify_models(&a),
        ["live".to_string()].into_iter().collect(),
        "the prune did not survive a restart"
    );
    assert!(
        reloaded.notify_models(&b).is_empty(),
        "a second device's dead opt-in outlived the prune"
    );
}

/// Enrolls a device with distinct, well-formed keys and returns its id.
fn enroll(reg: &mut Registry, seed: u8) -> String {
    let sign_pub = hex::encode([seed; 32]);
    let noise_pub = [seed.wrapping_add(100); 32];
    reg.enroll("iphone", &noise_pub, &sign_pub).unwrap();
    sign_pub
}

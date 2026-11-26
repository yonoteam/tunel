use tunneld::push::{should_drop_subscription, PushFailure, MAX_CONSECUTIVE_FAILURES};
use tunneld::registry::Registry;

/// Push-service HTTP 404 and 410 mean the subscription is gone under RFC 8030. Remove it
/// immediately to avoid repeated failed sends.
#[test]
fn an_endpoint_the_service_says_is_gone_is_dropped_at_once() {
    assert!(should_drop_subscription(PushFailure::Gone, 1));
}

/// A single HTTP 400 can result from a sender bug affecting every subscription. Require
/// repeated rejections before pruning, or one malformed message could delete all working
/// subscriptions.
#[test]
fn a_single_rejected_request_never_drops_a_subscription() {
    assert!(!should_drop_subscription(PushFailure::Rejected, 1));
    assert!(!should_drop_subscription(
        PushFailure::Rejected,
        MAX_CONSECUTIVE_FAILURES - 1
    ));
}

/// Repeated endpoint rejection triggers pruning. This reproduces a live observation: a
/// retired enrolment returned HTTP 400 for every notification while another endpoint
/// delivered successfully.
#[test]
fn a_rejection_that_keeps_repeating_drops_the_subscription() {
    assert!(should_drop_subscription(
        PushFailure::Rejected,
        MAX_CONSECUTIVE_FAILURES
    ));
}

/// Transient outages and timeouts do not establish an invalid subscription. Counting them
/// toward pruning could delete every subscription during an outage.
#[test]
fn an_outage_never_drops_a_subscription() {
    assert!(!should_drop_subscription(
        PushFailure::Transient,
        MAX_CONSECUTIVE_FAILURES * 10
    ));
}

/// Return the owning device id with each subscription to attribute failure counts and
/// diagnostic logs. Unattributed failures beside unlogged successes previously made working
/// push delivery look broken.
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

/// Persist removal of only the target subscription, or restart would restore the invalid
/// endpoint.
#[test]
fn dropping_one_subscription_spares_the_others_and_persists() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    // Drop the registry before reopening it because its lifetime holds the cross-process
    // file lock.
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

/// Persist pruning against the activity map so restart cannot restore obsolete resident
/// opt-ins. Preserve a live opt-in on another device to rule out clearing every preference.
#[test]
fn pruning_opt_ins_spares_what_is_still_running_and_persists() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("registry.json");
    // Drop the registry before reopening it because its lifetime holds the cross-process
    // file lock.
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

fn enroll(reg: &mut Registry, seed: u8) -> String {
    let sign_pub = hex::encode([seed; 32]);
    let noise_pub = [seed.wrapping_add(100); 32];
    reg.enroll("iphone", &noise_pub, &sign_pub).unwrap();
    sign_pub
}

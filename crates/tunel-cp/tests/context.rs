//! The daemon keeps context readings in memory and merges them in the shared activity-map
//! publication path. Persisting them would display stale values after restart and rewrite the
//! registry every turn. Merging at only one composition site would omit readings from
//! approval-triggered publications.

use tunel_cp::adapter::ShimToCp;
use tunel_cp::testing::CpBuilder;

fn reading(id: &str, used: u64, window: Option<u64>, pct: Option<u16>) -> ShimToCp {
    ShimToCp::ContextUsage {
        model_id: id.to_string(),
        used,
        window,
        pct,
        threshold_pct: None,
    }
}

#[test]
fn a_resident_that_has_not_reported_carries_no_context_on_its_row() {
    let cp = CpBuilder::new_temp_collecting();
    let id = cp.register_running("tunel-aaaa");
    let row = cp
        .published_activity()
        .models
        .into_iter()
        .find(|r| r.id == id)
        .expect("the resident is on the map");
    assert_eq!(row.context_pct, None);
    assert_eq!(row.context_used, None);
    assert_eq!(row.context_window, None);
    assert_eq!(row.context_threshold_pct, None);
}

#[test]
fn a_reading_reaches_the_row_the_session_screen_reads() {
    let cp = CpBuilder::new_temp_collecting();
    let id = cp.register_running("tunel-aaaa");
    cp.deliver_shim_message(ShimToCp::ContextUsage {
        model_id: id.clone(),
        used: 124_000,
        window: Some(200_000),
        pct: Some(62),
        threshold_pct: Some(97),
    })
    .unwrap();
    let row = cp
        .published_activity()
        .models
        .into_iter()
        .find(|r| r.id == id)
        .expect("the resident is on the map");
    assert_eq!(row.context_pct, Some(62));
    assert_eq!(row.context_used, Some(124_000));
    assert_eq!(row.context_window, Some(200_000));
    assert_eq!(row.context_threshold_pct, Some(97));
}

#[test]
fn a_harness_that_gave_no_window_reports_what_it_used_and_nothing_it_cannot_know() {
    // The screen distinguishes a reported token count without a window from a session that has
    // reported no context reading.
    let cp = CpBuilder::new_temp_collecting();
    let id = cp.register_running("tunel-aaaa");
    cp.deliver_shim_message(reading(&id, 40_000, None, None))
        .unwrap();
    let row = cp
        .published_activity()
        .models
        .into_iter()
        .find(|r| r.id == id)
        .expect("the resident is on the map");
    assert_eq!(row.context_used, Some(40_000));
    assert_eq!(row.context_window, None);
    assert_eq!(row.context_pct, None);
}

#[test]
fn a_reading_never_reaches_the_registry_file() {
    let cp = CpBuilder::new_temp_collecting();
    let id = cp.register_running("tunel-aaaa");
    cp.deliver_shim_message(reading(&id, 124_000, Some(200_000), Some(62)))
        .unwrap();
    let _ = cp.published_activity();
    let on_disk = std::fs::read_to_string(cp.dir.path().join("registry.json")).unwrap();
    assert!(
        !on_disk.contains("124000") && !on_disk.contains("context"),
        "a context reading was written to the registry: {on_disk}"
    );
}

#[test]
fn a_removed_resident_does_not_leave_its_number_behind_for_the_next_one() {
    // A removed resident id can be reused. Clear its reading so a new conversation cannot
    // inherit the old token count.
    let cp = CpBuilder::new_temp_collecting();
    // Use a stopped resident because `forget_resident` returns an `Ok` refusal word for a
    // running resident. Unwrapping that refusal would not prove removal.
    let id = cp.register_stopped("tunel-aaaa");
    cp.deliver_shim_message(reading(&id, 124_000, Some(200_000), Some(62)))
        .unwrap();
    assert_eq!(cp.forget_resident(&id).expect("forget"), "forgotten");
    let id = cp.register_running("tunel-aaaa");
    let row = cp
        .published_activity()
        .models
        .into_iter()
        .find(|r| r.id == id)
        .expect("the resident is on the map");
    assert_eq!(
        row.context_pct, None,
        "a new session inherited the old one's reading"
    );
}

#[test]
fn a_reading_does_not_publish_the_activity_map_by_itself() {
    // A harness can report usage several times per turn. Publish through the existing
    // heartbeat instead of sending a control frame for each reading.
    let cp = CpBuilder::new_temp_collecting();
    let id = cp.register_running("tunel-aaaa");
    let link = cp.collect_link();
    let before = link.bodies(proto::payload::MODELS).len();
    for pct in [10u16, 11, 12, 13] {
        cp.deliver_shim_message(reading(&id, 1, Some(2), Some(pct)))
            .unwrap();
    }
    assert_eq!(
        link.bodies(proto::payload::MODELS).len(),
        before,
        "a context reading published the activity map on its own"
    );
}

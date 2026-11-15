//! How full a resident's context is, from the shim to the activity map.
//!
//! The reading is the daemon's and never the registry's, and it is merged
//! inside the one funnel both map composition sites pass through. Both of those
//! are properties a test can lose silently — a reading held on disk looks
//! identical until a restart, and a merge at the wrong site looks identical
//! until an approval lands — so each has an assertion here that fails on the
//! wrong shape rather than on the wrong value.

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
    // The state that lets the screen give the right one of its two "no number"
    // explanations. `context_used` alone means somebody reported and could not
    // say against what; all four absent means nobody reported at all.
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
    // Two reasons this must not be durable, and this asserts the shape rather
    // than either symptom: the registry is rewritten whenever it changes and
    // this number moves every turn, and a reading that survived a restart would
    // be a stale number presented as current.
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
    // Ids are derived from the folder, so a session started again in the same
    // place takes the same id. A reading left behind would be the previous
    // occupant's number shown against a conversation that has none.
    let cp = CpBuilder::new_temp_collecting();
    // Stopped, not running: `forget` refuses a running resident and reports the
    // refusal by returning a word rather than erroring, so a test that only
    // unwraps would read "running" as a successful removal and pass for the
    // wrong reason. It did, before this line said `stopped`.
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
    // At least one harness emits its notification several times inside a single
    // turn. A publish apiece would put a control frame on the wire for every
    // model request a resident makes. The heartbeat that already publishes the
    // map picks the reading up.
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

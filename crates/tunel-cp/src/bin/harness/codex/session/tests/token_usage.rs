//! Projection of `thread/tokenUsage/updated` into `ContextUsage`.

use super::*;

#[test]
fn occupancy_comes_from_last_and_never_from_total() {
    // The figure `total` is cumulative across the whole thread and exceeds any window
    // long before the context is full. A gauge computed from it would show a
    // session with room left as overflowing.
    let usage = project_token_usage(
        "m",
        &json!({
            "threadId": "t", "turnId": "u",
            "tokenUsage": {
                "total": { "totalTokens": 900_000, "inputTokens": 900_000, "cachedInputTokens": 0,
                           "cacheWriteInputTokens": 0, "outputTokens": 0, "reasoningOutputTokens": 0 },
                "last":  { "totalTokens": 40_000,  "inputTokens": 39_000,  "cachedInputTokens": 30_000,
                           "cacheWriteInputTokens": 0, "outputTokens": 1_000, "reasoningOutputTokens": 0 },
                "modelContextWindow": 200_000
            }
        }),
    )
    .unwrap();
    match usage {
        ShimToCp::ContextUsage {
            used,
            window,
            pct,
            threshold_pct,
            ..
        } => {
            assert_eq!((used, window, pct), (40_000, Some(200_000), Some(20)));
            assert_eq!(threshold_pct, None, "Codex reports no threshold");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_null_context_window_still_reports_what_was_used() {
    // A null window means no percentage can be computed, not that no tokens
    // were used. Sending no message here would make "reported without a
    // window" indistinguishable from "never reported", and the phone shows a
    // different sentence for each.
    let usage = project_token_usage(
        "m",
        &json!({
            "threadId": "t", "turnId": "u",
            "tokenUsage": { "total": {}, "last": { "totalTokens": 40_000 },
                            "modelContextWindow": null }
        }),
    )
    .unwrap();
    match usage {
        ShimToCp::ContextUsage {
            used,
            window,
            pct,
            threshold_pct,
            ..
        } => {
            assert_eq!(used, 40_000);
            assert_eq!(window, None);
            assert_eq!(pct, None);
            assert_eq!(threshold_pct, None);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn no_usage_figure_at_all_reports_nothing() {
    // Unlike a null window, a missing `last.totalTokens` leaves no figure to
    // report, so the projection returns `None`.
    let usage = project_token_usage(
        "m",
        &json!({
            "threadId": "t", "turnId": "u",
            "tokenUsage": { "total": {}, "modelContextWindow": 200_000 }
        }),
    );
    assert!(usage.is_none());
}

#[test]
fn a_context_reading_reaches_the_control_plane_and_is_not_traced() {
    let s = a_session_with_no_running_turn("t-1");
    s.on_notification(
        "thread/tokenUsage/updated",
        json!({
            "threadId": "t-1", "turnId": "turn-1",
            "tokenUsage": {
                "total": {}, "last": { "totalTokens": 40_000 },
                "modelContextWindow": 200_000
            }
        }),
    );
    assert!(s.drain_traces().is_empty());
    let messages = s.drain_messages();
    assert!(
        messages
            .iter()
            .any(|m| matches!(m, ShimToCp::ContextUsage { used: 40_000, .. })),
        "{messages:?}"
    );
}

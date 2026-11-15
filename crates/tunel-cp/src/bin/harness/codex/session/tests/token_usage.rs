//! thread/tokenUsage/updated -> ContextUsage

use super::*;

#[test]
fn occupancy_comes_from_last_and_never_from_total() {
    // `total` is cumulative across the whole thread and passes any window
    // long before the window is actually full. A gauge built on it would
    // read a healthy session as overflowing.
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
    // A null window means there is no percentage to compute, not that
    // nothing happened. Sending nothing here would make "reported without
    // a window" indistinguishable from "never reported", and the phone
    // says a different sentence for each.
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
    // Distinct from a null window: here there is no `last.totalTokens` to
    // read at all, so there is nothing to report and nothing to guess.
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

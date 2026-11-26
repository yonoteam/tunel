/** Reader limits have separate purposes. Do not align them merely for consistency. */

/** Mirror the authoritative target in `crates/tunel-cp/src/read.rs` for prepend
 *  sizing only. A mismatch costs an extra round trip, never a gap in the span. */
export const WINDOW_TARGET_BYTES = 24 * 1024;

/** The reader shows a rail above this threshold for files too large to navigate comfortably by scrolling alone.
 *  The reader checks on 2026-08-28 used a 34 KB Markdown file without a rail
 *  and a 412 KB bundle with one.
 *  This usability threshold is independent of window, listing, line-count and
 *  preview limits. */
export const RAIL_ABOVE_BYTES = 256 * 1024;

/** The loaded-window cap bounds DOM size because `windowText` creates one row per line. Eviction can
 *  occur below `RAIL_ABOVE_BYTES`: windows must fit after serialization, so
 *  escape-heavy text may contain much less than the target byte count.
 *  At 9 KB per window, 32 windows total 288 KB, above the rail threshold.
 *  Still smaller windows can reach the cap in a file without a rail.
 *  An unbounded span can create tens of thousands of DOM nodes on a phone.
 *  Keep `nextRefill` alongside this cap so scrolling into an evicted region
 *  restores readable text, including in files without a rail. */
export const MAX_LOADED_WINDOWS = 32;

/** Mirror `crates/proto/src/preview.rs`, enforced by both daemons. Use the
 *  listing size to explain an oversized preview before requesting it: the
 *  wire has no size-specific refusal, so that request otherwise times out
 *  without a reply or reason after the default ten-second wait in `Conn`.
 *  The server remains authoritative if this copy differs.
 *  A stale copy can reject a valid preview or request one that times out,
 *  but cannot bypass the server limit. This document-size bound is independent
 *  of window, rail and DOM limits. */
export const PREVIEW_MAX_BYTES = 32 * 1024 * 1024;

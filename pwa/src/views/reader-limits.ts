/** The reader's own ceilings. Each says whose ceiling it is, because no two
 *  ceilings in this repository are the same number for the same reason. */

/** Mirrored from the server's `crates/tunel-cp/src/read.rs`, which is the
 *  authority. Used here only to size a prepend request: asking for slightly
 *  the wrong amount costs one extra round trip, never a hole. */
export const WINDOW_TARGET_BYTES = 24 * 1024;

/** Above this a file gets the rail as well as the scroll.
 *
 *  Its reason is the reader's thumb and nothing else. Under it a file is
 *  reachable by scrolling alone, so a Markdown file of about
 *  34 KB never shows a rail; a 412 KB bundle does. Not to be reconciled with
 *  the link's window ceiling, the listing cap, the line-count ceiling or the
 *  preview ceiling. */
export const RAIL_ABOVE_BYTES = 256 * 1024;

/** How many windows keep their text in the DOM at once.
 *
 *  `windowText` builds one row per line, so an unbounded span is tens of
 *  thousands of nodes on a phone.
 *
 *  **This does not guarantee eviction never happens below `RAIL_ABOVE_BYTES`,
 *  and an earlier draft of this comment claimed it did.** The server cuts a
 *  window by *serialized* fit, so escape-heavy text comes back well under the
 *  24 KiB target — at 9 KB a window, thirty-two of them is under 290 KB and a
 *  rail-less file can reach the cap. That is why `nextRefill` exists: a reader
 *  who scrolls back into an evicted region gets the text again. The cap bounds
 *  the DOM; the refill keeps the file readable. Neither alone is enough. */
export const MAX_LOADED_WINDOWS = 32;

/** The largest file that will be handed to a phone as a preview.
 *
 *  Mirrored from `crates/proto/src/preview.rs`, which is the authority and
 *  enforces it on both server hops. It is here because the phone can answer
 *  the question before spending a round trip on it: a listing row carries the
 *  size, and the wire has **no refusal shape for a preview at all** — a file
 *  over this ceiling is answered with silence, which reaches the operator ten
 *  seconds later as "nothing came back" and cannot name a reason. Refusing it
 *  here says the size instead.
 *
 *  Not a ceiling this end enforces: nothing about the app decides what the
 *  server serves. If the two ever disagree the server's is what holds, and
 *  the only cost of being stale here is a preview refused that would have
 *  worked, or asked for that comes back silent — the outcome this exists to
 *  avoid, not a way past the real limit.
 *
 *  Not to be reconciled with the three ceilings above: none of them is about
 *  what a phone will hold in a framed document. */
export const PREVIEW_MAX_BYTES = 32 * 1024 * 1024;

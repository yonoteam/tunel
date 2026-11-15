/**
 * Coalesces many requests to run `render` into a single call.
 *
 * Replaying a stopped session's trace can mean hundreds to thousands of
 * `frame` events, one per record — and each is delivered as its own
 * WebSocket message, which is its own queued task with a full microtask
 * checkpoint in between. A scheduler built on a microtask alone (`queueMicrotask`,
 * `Promise.resolve().then`) would still flush once per message and buy
 * nothing: the point of deferring is to span *several* of those tasks, not
 * just the current one. `requestAnimationFrame` does that — one callback
 * however many "frame" events landed since the last paint — while still
 * landing well within what reads as immediate for a single message on an
 * otherwise idle connection.
 *
 * Falls back to a zero-delay timer where there is no animation frame to hook
 * (a non-browser test environment, say) rather than requiring every caller to
 * know which environment it is in.
 */
export function coalesceRerender(render: () => void, scheduleTick: (cb: () => void) => void = defaultTick): () => void {
  let pending = false;
  return () => {
    if (pending) return;
    pending = true;
    scheduleTick(() => {
      pending = false;
      render();
    });
  };
}

function defaultTick(cb: () => void): void {
  const raf = (globalThis as { requestAnimationFrame?: (cb: FrameRequestCallback) => number }).requestAnimationFrame;
  if (typeof raf === 'function') raf(() => cb());
  else setTimeout(cb, 0);
}

/**
 * Batch renders across WebSocket messages during trace replay. Each message
 * is a separate task with a microtask checkpoint, so `queueMicrotask` or
 * `Promise.resolve().then` would still render once per message.
 * Use `requestAnimationFrame` to combine messages received before a paint
 * while keeping single-message rendering responsive. Fall back to a zero-delay
 * timer when animation frames are unavailable, including non-browser tests.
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

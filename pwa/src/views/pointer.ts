/** Drag controls need move events after the pointer leaves the starting
 *  element, and must release listeners when the gesture ends. Keep those
 *  requirements shared. The guards prevent interrupted drags and leaked
 *  document listeners, defects found in real gestures. Retain them when
 *  refactoring. Callers supply geometry and release behavior. */

/** Capture on the element with the gesture listeners, such as the knob or
 *  rail ball. Capturing on its track would retarget moves away from those
 *  listeners. Without capture, moving outside the element interrupts the drag.
 *
 *  Handle missing ids and methods in jsdom, which lacks `PointerEvent` and
 *  `setPointerCapture`, and browser exceptions for inactive ids. Returning
 *  false requires the caller to bind a fallback, not end the gesture.
 *  The WebKit tests in `pwa/test/device/` exercise successful browser capture
 *  and spy on `setPointerCapture` to distinguish it from the fallback. The
 *  jsdom gesture tests cannot establish that browser capture succeeds. */
export function pointerCapture(
  target: Element,
): (id: number | undefined, take: boolean) => boolean {
  return (id, take) => {
    if (id === undefined) return false;
    const fn = take ? target.setPointerCapture : target.releasePointerCapture;
    if (typeof fn !== 'function') return false;
    try {
      fn.call(target, id);
      return true;
    } catch {
      return false;
    }
  };
}

/** Bind document listeners only after capture fails, and remove them at
 *  gesture end. Otherwise the control would respond to unrelated pointers.
 *  Idempotent start and stop tolerate duplicate pointer-up paths or late releases.
 *  Capture-phase listeners receive events even if another element stops bubbling.
 *
 *  This fallback preserves drags outside the control but does not retarget
 *  events or stop propagation or default actions. The element under the pointer
 *  also receives them. Keep the capture spy test: a working fallback can conceal
 *  a regression in actual pointer capture. */
export function documentFallback(handlers: {
  move: (e: Event) => void;
  up: (e: Event) => void;
  cancel: (e: Event) => void;
}): { listen: () => void; stop: () => void } {
  let bound = false;
  return {
    listen(): void {
      if (bound) return;
      bound = true;
      document.addEventListener('pointermove', handlers.move, true);
      document.addEventListener('pointerup', handlers.up, true);
      document.addEventListener('pointercancel', handlers.cancel, true);
    },
    stop(): void {
      if (!bound) return;
      bound = false;
      document.removeEventListener('pointermove', handlers.move, true);
      document.removeEventListener('pointerup', handlers.up, true);
      document.removeEventListener('pointercancel', handlers.cancel, true);
    },
  };
}

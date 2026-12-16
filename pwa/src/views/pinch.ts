/** Dispatched on the target, bubbling, as a pinch starts and as it ends,
 *  for the diagnostics recorder. `cancel` is the browser taking the fingers
 *  away, or a new touch beginning before the pinch's lifts arrived; `moves`
 *  counts the finger movements that reached the target. */
export const PINCH_EVENT = 'tunel-pinch';
export interface PinchDetail { phase: 'start' | 'end' | 'cancel'; moves: number; ratio: number }

export interface PinchHandlers {
  /** Two fingers are down. `mid` is the point between them, in client pixels. */
  begin(mid: { x: number; y: number }): void;
  /** The distance between the fingers over the distance when they landed. */
  move(ratio: number): void;
  /** Fewer than two fingers remain, and the last one lifted. */
  end(): void;
  /** The browser took the fingers away, or a new touch began while this
   *  pinch was still going: undo what `move` showed and commit nothing. */
  cancel(): void;
}

/** Follow a two-finger pinch on `target`. A third finger starts nothing.
 *  When one of three lifts, the pinch goes on between the two that remain
 *  from the ratio it had reached, so the scale does not jump. One finger is
 *  left to scroll natively, so the target needs `touch-action: pan-x pan-y`. */
export function trackPinch(target: HTMLElement, on: PinchHandlers): void {
  const pointers = new Map<number, { x: number; y: number }>();
  let d0 = 0;
  let ratio = 1;
  let moves = 0;
  const report = (detail: PinchDetail) =>
    target.dispatchEvent(new CustomEvent<PinchDetail>(PINCH_EVENT, { bubbles: true, detail }));
  const pair = () => [...pointers.values()];
  const distance = () => {
    const [a, b] = pair();
    return a && b ? Math.hypot(a.x - b.x, a.y - b.y) : 0;
  };
  target.addEventListener('pointerdown', (e: PointerEvent) => {
    // The first finger of a new touch: any finger still held is one whose
    // lift never reached the target (it went to a node a redraw had
    // replaced, or the browser kept it), and a pinch still going is over.
    if (e.isPrimary) {
      if (d0 > 0) {
        d0 = 0;
        on.cancel();
        report({ phase: 'cancel', moves, ratio });
      }
      pointers.clear();
    }
    pointers.set(e.pointerId, { x: e.clientX, y: e.clientY });
    if (pointers.size !== 2) return;
    d0 = distance();
    ratio = 1;
    moves = 0;
    if (d0 <= 0) return;
    const [a, b] = pair();
    on.begin({ x: (a!.x + b!.x) / 2, y: (a!.y + b!.y) / 2 });
    report({ phase: 'start', moves, ratio });
  });
  target.addEventListener('pointermove', (e: PointerEvent) => {
    if (!pointers.has(e.pointerId)) return;
    pointers.set(e.pointerId, { x: e.clientX, y: e.clientY });
    if (d0 <= 0) return;
    ratio = distance() / d0;
    moves += 1;
    on.move(ratio);
  });
  const lift = (e: PointerEvent) => {
    pointers.delete(e.pointerId);
    if (d0 <= 0) return;
    if (pointers.size >= 2) {
      d0 = distance() / ratio || d0;
      return;
    }
    d0 = 0;
    const cancelled = e.type === 'pointercancel';
    if (cancelled) on.cancel(); else on.end();
    report({ phase: cancelled ? 'cancel' : 'end', moves, ratio });
  };
  target.addEventListener('pointerup', lift);
  target.addEventListener('pointercancel', lift);
  // `touch-action` leaves panning to the browser, and with the fingers close
  // together the start of a pinch can read as a two-finger pan: the browser
  // then takes the fingers and cancels the pinch after a few moves. Refusing
  // the browser any move made with two or more fingers keeps them with the
  // pinch; one finger still scrolls natively.
  target.addEventListener('touchmove', (e: TouchEvent) => {
    if (e.touches.length >= 2 && e.cancelable) e.preventDefault();
  }, { passive: false });
}

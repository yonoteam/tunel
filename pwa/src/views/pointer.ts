/** The two pieces of pointer plumbing every drag control in this app needs,
 *  and neither of which is obvious enough to be re-derived correctly.
 *
 *  A control the finger *carries* — a slide-to-confirm knob, a scroll rail's
 *  ball — has the same two problems whatever direction it travels in and
 *  whatever it does on release: the event stream has to keep arriving after
 *  the finger has left the small element it started on, and whatever was
 *  bound to catch it has to be unbound the moment the gesture ends. Both
 *  answers below were paid for by real defects; the comments are why the code
 *  is the shape it is, and are the reason not to "simplify" the guards out.
 *
 *  These are deliberately unopinionated about geometry. They know nothing
 *  about axes, thresholds, fractions or what a release means — a caller owns
 *  all of that. */

/** Takes or releases the pointer on `target`, and says whether it worked.
 *
 *  Without capture the gesture dies the instant the finger leaves the
 *  element, which is precisely what dragging it does: the moves land on
 *  whatever is under the finger instead and the control stops halfway across
 *  its track. `pwa/test/device/stories.test.ts` performs a real gesture in
 *  real WebKit and spies on `setPointerCapture` to check this actually ran —
 *  hence the capture, hence the document fallback below, and hence this note.
 *  That spy is the only thing in this repository that executes this branch.
 *
 *  Take it on the element the listeners are on — the knob, the ball — and not
 *  on its track: capture retargets the event stream at the capturing element,
 *  so a track that captured would swallow every move before the moving part's
 *  own handler ever saw one.
 *
 *  Guarded three ways because jsdom implements neither `setPointerCapture`
 *  nor `PointerEvent`: no pointer id at all, no method on the element, and a
 *  real browser throwing for an id that is no longer active. A caller reads
 *  the `false` as "capture was refused, bind the fallback"; it must never be
 *  read as "the gesture is over". */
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

/** What a gesture binds when the browser would not let the element capture
 *  the pointer.
 *
 *  Listening on the document for the length of one drag is the only other
 *  place the stream can be caught once the finger is off a 44px control —
 *  without it a refused capture means the control stops dead mid-track.
 *
 *  Bind it only when capture actually fails, and take it off the moment the
 *  gesture ends: a control that left listeners on the document would answer
 *  to every pointer on the screen. `listen`/`stop` are idempotent so that a
 *  stray second `pointerup` — an overlapping event path, a capture released
 *  late — cannot double-bind or double-remove.
 *
 *  Capture phase, so this sees the event even where something between the
 *  document and the control stops its propagation.
 *
 *  It is not the equal of real capture and must not be treated as one: it
 *  only *listens*, never calling `stopPropagation`/`preventDefault`, so the
 *  genuinely hit-tested element under the finger receives the same event too.
 *  Because it silently covers for a broken capture, nothing notices a
 *  regression to it without the direct spy named above. */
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

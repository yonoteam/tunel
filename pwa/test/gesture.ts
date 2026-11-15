/** Driving a slide-to-confirm by hand.
 *
 *  jsdom implements no `PointerEvent` constructor at all and no pointer
 *  capture, so a gesture here is a sequence of `MouseEvent`s carrying the
 *  pointer type names. They reach the same listeners a real pointer stream
 *  does — what they cannot exercise is the capture, which is why the guard
 *  around it in `slider.ts` says so out loud.
 *
 *  It has no layout either: every measurement reads zero, so the track is
 *  given a width to be slid across. `TRACK_WIDTH` is the number the pointer
 *  distances below are computed from; the knob's usable span is a little less
 *  (see `KNOB_INSET`), which only means the fractions here are, if anything,
 *  slightly generous — a drag asked for at 0.55 lands near 0.57 and a drag
 *  asked for at 1 lands past the end and clamps. Both stay well clear of the
 *  0.75 threshold they are on either side of. */
export const TRACK_WIDTH = 200;

/** The id every synthetic pointer in these tests carries. A real pointer
 *  stream has one, and the code under test reads it before it asks for the
 *  capture — an event without one would take an early return and the capture
 *  would never be attempted at all. */
export const POINTER_ID = 1;

function pointer(type: string, clientX: number): MouseEvent {
  const e = new MouseEvent(type, { clientX, bubbles: true });
  Object.defineProperty(e, 'pointerId', { value: POINTER_ID, configurable: true });
  return e;
}

/** Gives a track a width, since nothing in jsdom has one. */
function measurable(track: HTMLElement, width = TRACK_WIDTH): HTMLElement {
  Object.defineProperty(track, 'clientWidth', { value: width, configurable: true });
  return track;
}

export function knobOf(track: HTMLElement): HTMLElement {
  const knob = track.querySelector('[data-slider-knob]');
  if (!knob) throw new Error('that control has no slider knob; it is not a slide-to-confirm');
  return knob as HTMLElement;
}

/** Carries the knob `toFraction` of the way along and, unless told otherwise,
 *  lets go there. */
export function slide(track: HTMLElement, toFraction = 1, release = true): void {
  if (track.clientWidth === 0) measurable(track);
  const knob = knobOf(track);
  const to = TRACK_WIDTH * toFraction;
  knob.dispatchEvent(pointer('pointerdown', 0));
  knob.dispatchEvent(pointer('pointermove', to));
  if (release) knob.dispatchEvent(pointer('pointerup', to));
}

/** A tap: pressed and released without going anywhere — the mis-touch the
 *  whole control exists to refuse.
 *
 *  The trailing `click` is not decoration. A browser synthesises one after a
 *  tap, so a stray `click` listener anywhere on the control would fire on a
 *  brushed screen — and a gesture built only from pointer events cannot see
 *  one. Dispatched on the knob and left to bubble, so a listener on either the
 *  knob or the track around it is caught. */
export function tapKnob(track: HTMLElement): void {
  if (track.clientWidth === 0) measurable(track);
  const knob = knobOf(track);
  knob.dispatchEvent(pointer('pointerdown', 0));
  knob.dispatchEvent(pointer('pointerup', 0));
  knob.dispatchEvent(pointer('click', 0));
}

/** Ends a gesture that was left held, the way iOS does when a system gesture
 *  takes the pointer away. Tests that assert on a knob mid-travel use it to
 *  put the control down afterwards. */
export function cancel(track: HTMLElement): void {
  knobOf(track).dispatchEvent(pointer('pointercancel', 0));
}

/** Drives a gesture whose move and release land somewhere else entirely —
 *  which is what dragging does the moment the finger leaves the 44px knob.
 *  Only the press is on the knob; everything after it goes to `elsewhere`,
 *  and can only reach the control through the pointer capture or through the
 *  document-level fallback that stands in when capture is refused. */
export function slideOffTheKnob(track: HTMLElement, elsewhere: HTMLElement, toFraction = 1): void {
  if (track.clientWidth === 0) measurable(track);
  const to = TRACK_WIDTH * toFraction;
  knobOf(track).dispatchEvent(pointer('pointerdown', 0));
  elsewhere.dispatchEvent(pointer('pointermove', to));
  elsewhere.dispatchEvent(pointer('pointerup', to));
}

/** A second release with no press in front of it, the shape an overlapping
 *  event path (a late capture release, a synthesised compatibility event)
 *  arrives in. */
export function strayRelease(track: HTMLElement, atFraction = 1): void {
  knobOf(track).dispatchEvent(pointer('pointerup', TRACK_WIDTH * atFraction));
}

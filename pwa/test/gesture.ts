/** jsdom has no `PointerEvent` constructor or pointer capture. These
 *  `MouseEvent`s use pointer event names to invoke the listeners, but cannot
 *  test capture. The guard in `slider.ts` permits this test environment.
 *
 *  jsdom also reports zero layout dimensions, so the tests supply a track
 *  width. Pointer distances use `TRACK_WIDTH`, while `KNOB_INSET` reduces the
 *  usable span. A fraction of 0.55 therefore reaches about 0.57, and 1 clamps
 *  at the end. Both remain clear of the 0.75 confirmation threshold. */
export const TRACK_WIDTH = 200;

/** Without a pointer id, the handler returns before attempting capture,
 *  so every synthetic pointer event must include one. */
export const POINTER_ID = 1;

function pointer(type: string, clientX: number): MouseEvent {
  const e = new MouseEvent(type, { clientX, bubbles: true });
  Object.defineProperty(e, 'pointerId', { value: POINTER_ID, configurable: true });
  return e;
}

function measurable(track: HTMLElement, width = TRACK_WIDTH): HTMLElement {
  Object.defineProperty(track, 'clientWidth', { value: width, configurable: true });
  return track;
}

export function knobOf(track: HTMLElement): HTMLElement {
  const knob = track.querySelector('[data-slider-knob]');
  if (!knob) throw new Error('that control has no slider knob; it is not a slide-to-confirm');
  return knob as HTMLElement;
}

export function slide(track: HTMLElement, toFraction = 1, release = true): void {
  if (track.clientWidth === 0) measurable(track);
  const knob = knobOf(track);
  const to = TRACK_WIDTH * toFraction;
  knob.dispatchEvent(pointer('pointerdown', 0));
  knob.dispatchEvent(pointer('pointermove', to));
  if (release) knob.dispatchEvent(pointer('pointerup', to));
}

/** A tap must not confirm the action. Browsers synthesise a `click` after
 *  a tap, so dispatch it too: pointer events alone would miss an accidental
 *  click listener. Bubbling from the knob tests listeners on both knob and
 *  track. */
export function tapKnob(track: HTMLElement): void {
  if (track.clientWidth === 0) measurable(track);
  const knob = knobOf(track);
  knob.dispatchEvent(pointer('pointerdown', 0));
  knob.dispatchEvent(pointer('pointerup', 0));
  knob.dispatchEvent(pointer('click', 0));
}

/** iOS cancels the pointer when a system gesture interrupts a drag. Use
 *  cancellation to clean up tests that inspect a partially dragged knob. */
export function cancel(track: HTMLElement): void {
  knobOf(track).dispatchEvent(pointer('pointercancel', 0));
}

/** After a finger leaves the 44px knob, move and release events target
 *  another element. The control receives them only through pointer capture
 *  or the document-level fallback used when capture fails. */
export function slideOffTheKnob(track: HTMLElement, elsewhere: HTMLElement, toFraction = 1): void {
  if (track.clientWidth === 0) measurable(track);
  const to = TRACK_WIDTH * toFraction;
  knobOf(track).dispatchEvent(pointer('pointerdown', 0));
  elsewhere.dispatchEvent(pointer('pointermove', to));
  elsewhere.dispatchEvent(pointer('pointerup', to));
}

/** A late capture release or synthesised compatibility event can deliver
 *  a second release without another press. */
export function strayRelease(track: HTMLElement, atFraction = 1): void {
  knobOf(track).dispatchEvent(pointer('pointerup', TRACK_WIDTH * atFraction));
}

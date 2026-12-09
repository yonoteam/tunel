import { el } from './parts.js';
import { documentFallback, pointerCapture } from './pointer.js';

/** The slider requires this fraction of track travel on release. Shorter
 * gestures reset without confirming. */
export const SLIDE_THRESHOLD = 0.75;

/** The knob inset matches `.slider-knob`'s left and top inset in CSS, in pixels.
 * Compute travel in pixels: `translateX(100%)` uses the knob's own width, so a
 * 44px knob would move only 44px while the fill crossed the track. */
export const KNOB_INSET = 4;

/** Generate unique caption ids for `aria-describedby`. Labels can repeat
 * across session shells and would resolve duplicate ids to the wrong
 * caption. */
let captionSeq = 0;

/** Update visible and accessible labels together so both name the same
 * irreversible action. Keep this separate from construction for callers that
 * change an existing control's action. */
export function setSlideLabel(track: HTMLElement, label: string): void {
  const text = track.querySelector('.slider-label');
  if (text) text.textContent = label;
  track.setAttribute('aria-label', `${label}. Slide to confirm.`);
}

/** Publish a slider's availability. It is not a native button: its pointer
 * and keyboard paths both read `aria-disabled`, and the class shows the
 * operator why a slide does nothing. */
export function setSlideAvailable(track: HTMLElement, available: boolean): void {
  track.setAttribute('aria-disabled', String(!available));
  track.classList.toggle('is-disabled', !available);
}

/** The control requires a deliberate slide for consequential actions such as
 * stopping a working resident or sending text that cannot be retracted.
 * Accidental taps must not trigger them.
 *
 * Provide keyboard and assistive activation for users unable to slide. Both
 * activation paths must obey the same availability state. */
export function slideToConfirm(opts: {
  label: string;
  caption?: string;
  className: string;
  /** Identify the action on the knob rather than leaving an unlabelled disc. */
  glyph?: () => SVGElement;
  onConfirm: () => void;
}): HTMLElement {
  const track = el('div', { className: `slider ${opts.className}` });
  track.setAttribute('data-slider', 'idle');
  track.setAttribute('role', 'button');
  track.setAttribute('tabindex', '0');

  const fill = el('div', { className: 'slider-fill' });
  const text = el('span', { className: 'slider-label' }, opts.label);
  const knob = el('div', { className: 'slider-knob' });
  knob.setAttribute('data-slider-knob', '');
  // Measure the actual pointer target, the 44px knob. The track's button
  // role is for keyboard activation, so measuring only that 52px box would
  // miss an undersized knob. `data-tap` opts this non-native control into
  // `assertTargets` for every slider, including Send, Stop and deploy
  // approval.
  knob.setAttribute('data-tap', '');
  if (opts.glyph) knob.appendChild(opts.glyph());
  track.append(fill, text);
  if (opts.caption) {
    // The track's `aria-label` masks descendant text. Link the caption as a
    // description so assistive technology also announces the Stop caption's
    // explanation that the session can be resumed.
    const cap = el('small', { className: 'slider-cap' }, opts.caption);
    cap.id = `slider-cap-${++captionSeq}`;
    track.setAttribute('aria-describedby', cap.id);
    track.appendChild(cap);
  }
  track.appendChild(knob);
  setSlideLabel(track, opts.label);

  let startX = 0;
  let dragging = false;

  /** Capture on the knob. See `pointerCapture` in `pointer.ts` for its guards
   * and the document fallback's constraints. */
  const capture = pointerCapture(knob);

  /** Read the DOM attribute that `refreshSendState` updates between renders,
   * rather than caching a second availability decision. */
  const unavailable = (): boolean => track.getAttribute('aria-disabled') === 'true';

  /** The travel span is in pixels after subtracting knob width and both insets.
   * Detached elements and jsdom can measure zero: reject that gesture instead
   * of dividing by an unavailable span. */
  const span = (): number => {
    const s = track.clientWidth - knob.offsetWidth - KNOB_INSET * 2;
    return s > 0 ? s : 0;
  };

  const fractionAt = (clientX: number): number => {
    const s = span();
    return s > 0 ? (clientX - startX) / s : 0;
  };

  const setFraction = (f: number): void => {
    const clamped = Math.min(Math.max(f, 0), 1);
    const s = span();
    knob.style.transform = `translateX(${clamped * s}px)`;
    // Align the fill with the knob's far edge so both move together.
    fill.style.width = `${KNOB_INSET + knob.offsetWidth + clamped * s}px`;
    track.setAttribute('data-slider', clamped >= SLIDE_THRESHOLD ? 'armed' : 'idle');
  };

  const onMove = (e: Event): void => {
    if (!dragging) return;
    setFraction(fractionAt((e as PointerEvent).clientX));
  };

  const finish = (e: Event): void => {
    const pe = e as PointerEvent;
    capture(pe.pointerId, false);
    if (!dragging) return;
    const f = fractionAt(pe.clientX);
    // Reset before confirming so a duplicate `pointerup`, including from
    // overlapping capture and fallback paths, cannot fire again.
    reset();
    if (unavailable()) return;
    if (f >= SLIDE_THRESHOLD) opts.onConfirm();
  };

  const onCancel = (e: Event): void => {
    capture((e as PointerEvent).pointerId, false);
    reset();
  };

  // Listen on the document only when capture fails, otherwise a drag stops
  // when the finger leaves the knob. Stop fallback listeners when the
  // gesture ends. Tests must spy on capture as well as complete a slide: a
  // successful fallback alone would hide a regression in capture.
  const fallback = documentFallback({ move: onMove, up: finish, cancel: onCancel });

  function reset(): void {
    dragging = false;
    fallback.stop();
    setFraction(0);
  }

  knob.addEventListener('pointerdown', (e) => {
    if (unavailable()) return;
    const pe = e as PointerEvent;
    dragging = true;
    startX = pe.clientX;
    if (!capture(pe.pointerId, true)) fallback.listen();
  });
  knob.addEventListener('pointermove', onMove);
  knob.addEventListener('pointerup', finish);
  knob.addEventListener('pointercancel', onCancel);

  // Prevent iOS from treating knob drags as container scrolling. Even with
  // `touch-action:none`, sliders under cards in scrollable `#app` received
  // `pointercancel` on vertical drift and reset mid-slide. Preventing the
  // touch default blocks the pan while preserving pointer events. Use
  // non-passive listeners so `preventDefault` applies, only on the knob so
  // label touches can still scroll the page.
  const holdTouch = (e: Event): void => { if (e.cancelable) e.preventDefault(); };
  knob.addEventListener('touchstart', holdTouch, { passive: false });
  knob.addEventListener('touchmove', holdTouch, { passive: false });

  // A key press on a focused control needs no protection against accidental
  // swipes. Allow it without a slide, under the same availability check as
  // pointer activation. Match native buttons: Enter fires on keydown, Space
  // on keyup, permitting cancellation by moving focus before releasing Space.
  track.addEventListener('keydown', (e) => {
    const key = (e as KeyboardEvent).key;
    // Prevent Space's default page scroll before activation on keyup.
    if (key === ' ') { e.preventDefault(); return; }
    if (key !== 'Enter') return;
    e.preventDefault();
    if (unavailable()) return;
    opts.onConfirm();
  });
  track.addEventListener('keyup', (e) => {
    if ((e as KeyboardEvent).key !== ' ') return;
    e.preventDefault();
    if (unavailable()) return;
    opts.onConfirm();
  });

  // Set the initial fill width now so the control looks the same before and
  // after its first gesture.
  setFraction(0);

  return track;
}

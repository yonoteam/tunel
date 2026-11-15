import { el } from './parts.js';
import { documentFallback, pointerCapture } from './pointer.js';

/** How far along the track the knob must be carried before a release counts.
 *  Below this the gesture reads as a mis-touch and the knob snaps back. */
export const SLIDE_THRESHOLD = 0.75;

/** The gap between the knob and the track's edge, in px — the same number the
 *  stylesheet gives `.slider-knob`'s `left` and `top`, and the two have to
 *  agree because the knob's travel is measured from it.
 *
 *  It exists as a constant because the obvious way to move a knob is wrong:
 *  a percentage inside `translateX()` resolves against the *knob's own* width,
 *  not the track's, so `translateX(100%)` moves a 44px knob 44px and no
 *  further. The fill would sweep the whole track while the knob crawled a
 *  thumb's width and never arrived. The travel is therefore computed in
 *  pixels, across the span the knob can actually cross. */
export const KNOB_INSET = 4;

/** Ids for the caption elements an `aria-describedby` has to point at. A
 *  counter rather than anything derived from the label, because a session
 *  screen rebuilt for a different model would otherwise mint the same id
 *  twice and the description would resolve to whichever node came first. */
let captionSeq = 0;

/** What this control is called, on the screen and to a screen reader at once.
 *
 *  The two must not drift: a slider's visible text and its `aria-label` name
 *  the same unretractable action, so both are set together rather than in
 *  two places that could disagree. `slideToConfirm` is the only caller today
 *  — every slider's label is fixed for its lifetime — but this stays
 *  separate from construction because a control whose action can change
 *  after it exists needs the same guarantee applied twice. */
export function setSlideLabel(track: HTMLElement, label: string): void {
  const text = track.querySelector('.slider-label');
  if (text) text.textContent = label;
  track.setAttribute('aria-label', `${label} — slide to confirm`);
}

/** A control you have to mean. Both the actions it guards are consequential
 *  and neither is retractable: a stop ends a resident mid-work, and a send
 *  puts a half-typed line into a working harness's stdin. A tap target you can
 *  brush is the wrong affordance for either.
 *
 *  Keyboard and assistive technology get a plain activation path — a gesture
 *  nobody can perform is not a safeguard, it is a wall. That path obeys the
 *  same availability rule the pointer one does; a control that refuses a
 *  finger and accepts a Return key is not disabled, it is only pretending. */
export function slideToConfirm(opts: {
  label: string;
  caption?: string;
  className: string;
  /** An optional mark for the knob, so the thumb is aiming at something that
   *  says which of the two actions this is rather than at a bare disc. */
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
  // The knob, not the track, is what a finger actually presses —
  // `pointerdown` is bound on it below, and the track around it does
  // nothing on its own. `role="button"` is on the track (above) for the
  // keyboard path, but `assertTargets` (`parts.ts`) measures the track's
  // 52px-tall box under that selector and never sees the knob at all,
  // which sits at exactly 44px — the minimum, not comfortably over it.
  // `data-tap` is `assertTargets`'s general opt-in for a control that is
  // neither a native element nor carrying `role="button"` itself, and
  // every slider in the app (Send, Stop, and now the deploy card) shares
  // this one construction, so setting it here is what makes the gate see
  // the real target on all of them at once, the kill switch included.
  knob.setAttribute('data-tap', '');
  if (opts.glyph) knob.appendChild(opts.glyph());
  track.append(fill, text);
  if (opts.caption) {
    // The caption is what tells the operator a stop is not the end of the
    // session. An `aria-label` on the track masks every bit of text inside it,
    // so without this the one reassurance the control offers is announced to
    // nobody — it is described rather than swallowed.
    const cap = el('small', { className: 'slider-cap' }, opts.caption);
    cap.id = `slider-cap-${++captionSeq}`;
    track.setAttribute('aria-describedby', cap.id);
    track.appendChild(cap);
  }
  track.appendChild(knob);
  setSlideLabel(track, opts.label);

  let startX = 0;
  let dragging = false;

  /** Taken on the knob and not on the track — see `pointerCapture`'s note in
   *  `pointer.ts`, which is where the three guards and the reasoning for both
   *  this and the document fallback below now live. */
  const capture = pointerCapture(knob);

  /** Whether this control is currently available, read off the DOM rather than
   *  from a closure variable — so the one place that decides whether Send is
   *  available (`refreshSendState`) stays the one place that decides it, the
   *  rule the old disabled button already had. */
  const unavailable = (): boolean => track.getAttribute('aria-disabled') === 'true';

  /** How far the knob can actually move, in px: the track's width less the
   *  knob and the inset at either end. Zero before anything has been laid out
   *  (jsdom measures nothing, and neither does an unpainted element), in which
   *  case there is no gesture to be had and the control refuses rather than
   *  dividing by a width it does not have. */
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
    // The fill ends where the knob ends, so the sweep reads as one movement
    // rather than as two travelling at different speeds.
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
    // Cleared first, so a stray second `pointerup` — an overlapping event path,
    // a capture released late — finds nothing left to fire.
    reset();
    if (unavailable()) return;
    if (f >= SLIDE_THRESHOLD) opts.onConfirm();
  };

  const onCancel = (e: Event): void => {
    capture((e as PointerEvent).pointerId, false);
    reset();
  };

  // The fallback, for a gesture the browser would not let the knob capture:
  // without it a refused capture means the knob stops dead the moment the
  // finger leaves the 44px disc. Bound only when capture actually fails and
  // dropped the moment the gesture ends — `documentFallback` in `pointer.ts`
  // carries the rest of the reasoning, including why a spy on
  // `setPointerCapture` and not a passing slide is what guards against a
  // silent regression to this path.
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

  // A finger on the knob is never a scroll, said in the one way iOS always
  // obeys. `touch-action:none` on the knob (app.css) says it too, but the
  // sliders that snap back are the ones inside a container that can scroll
  // (`#app` on the landing, under a deploy or root card), while Send and Stop
  // sit where `#app` has nothing to scroll. When that container takes a drag
  // with any vertical drift as its own pan, the browser ends the pointer with
  // `pointercancel`, `onCancel` resets, and the knob springs back from
  // wherever the thumb had carried it. Cancelling the touch's default action
  // keeps the pan from starting; pointer events still arrive, so nothing
  // below changes. Not passive, or `preventDefault` is ignored. On the knob
  // only: a touch on the track's label still scrolls the page.
  const holdTouch = (e: Event): void => { if (e.cancelable) e.preventDefault(); };
  knob.addEventListener('touchstart', holdTouch, { passive: false });
  knob.addEventListener('touchmove', holdTouch, { passive: false });

  // The accessible path. Not a shortcut around the safeguard: a keyboard has
  // no accidental swipe to protect against, and a deliberate key on a focused
  // control is already deliberate. It is not a shortcut around availability
  // either — both keys check the same attribute the pointer path does.
  //
  // Enter acts on the way down and Space on the way up, which is what a native
  // button does. The difference matters: Space held down on a button can still
  // be escaped by moving focus away before releasing it, and a control that
  // fired on the way down would take that back.
  track.addEventListener('keydown', (e) => {
    const key = (e as KeyboardEvent).key;
    // Space scrolls the page by default. Suppressed here, acted on below.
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

  // The resting state is set here rather than left to the first gesture to
  // establish: without it the fill carries no width until something resets it,
  // and the control has one look before it is ever touched and another
  // afterwards.
  setFraction(0);

  return track;
}

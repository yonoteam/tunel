/** The model wheel reuses unchanged rows so redraws do not reset a partially scrolled wheel.
 *  Read `scrollTop` in `centredId` when launching, rather than caching the
 *  choice at scroll end, so mid-scroll launches use the currently marked row.
 *
 *  Complete CSS snapping by aligning to the nearest row after scrolling ends.
 *  This is already the row `centredId` reports, so alignment preserves the choice.
 *  Measured in Playwright WebKit at iPhone metrics: after two arrow-key presses,
 *  the wheel stopped 5 to 7px short of a row in 6 of 20 trials and remained
 *  there for 3s until focus left it. */

import type { WheelEntry } from '../model/launch-models.js';
import { el } from './parts.js';

/** Row height and scroll increment in pixels. Each row is a full touch target. */
export const WHEEL_ROW_PX = 44;
/** The visible row count includes the selected row and equal numbers of rows above and below it. */
export const WHEEL_VISIBLE_ROWS = 5;
export const PLACE_TAG = { local: 'local', cloud: 'cloud' } as const;

/** Stop reducing scale beyond this distance from the centre, in rows. */
const SHRINK_ROWS = 3;
const SHRINK_PER_ROW = 0.06;
/** Padding lets the first and last rows reach the selection band. */
const PAD_ROWS = (WHEEL_VISIBLE_ROWS - 1) / 2;
/** Without `scrollend`, count drawn frames without movement. Elapsed time
 *  cannot establish that scrolling stopped while painting was suspended. */
export const WHEEL_SETTLE_QUIET_FRAMES = 8;

export interface WheelView {
  rows: readonly WheelEntry[];
  /** Recently used entries form a prefix of `rows`. */
  recentCount: number;
  /** Initial row id to centre. */
  opening?: string;
}

export interface Wheel {
  el: HTMLElement;
  /** Read the current scroll position, including during a gesture. */
  centredId(): string | undefined;
  update(view: WheelView): void;
}

export function mountWheel(slot: HTMLElement, view: WheelView): Wheel {
  const root = el('div', { className: 'model-wheel' });
  const band = el('div', { className: 'model-wheel-band' });
  band.setAttribute('aria-hidden', 'true');
  const scroller = el('div', { className: 'model-wheel-scroller' });
  scroller.setAttribute('data-model-wheel', '');
  scroller.style.height = `${WHEEL_ROW_PX * WHEEL_VISIBLE_ROWS}px`;
  band.style.top = `${WHEEL_ROW_PX * PAD_ROWS}px`;
  band.style.height = `${WHEEL_ROW_PX}px`;
  root.append(band, scroller);

  let rows: readonly WheelEntry[] = [];
  let recentCount = 0;
  let buttons: HTMLElement[] = [];

  const indexAt = (): number =>
    Math.max(0, Math.min(rows.length - 1, Math.round(scroller.scrollTop / WHEEL_ROW_PX)));

  const centredId = (): string | undefined => rows[indexAt()]?.id;

  const paint = (): void => {
    const mid = scroller.scrollTop / WHEEL_ROW_PX;
    const centre = indexAt();
    buttons.forEach((b, i) => {
      const d = Math.min(SHRINK_ROWS, Math.abs(i - mid));
      const face = b.firstElementChild as HTMLElement;
      face.style.transform = `scale(${round(1 - SHRINK_PER_ROW * d)})`;
      b.toggleAttribute('data-centred', i === centre);
    });
  };

  const centreOn = (id: string | undefined): void => {
    const i = id === undefined ? -1 : rows.findIndex((r) => r.id === id);
    scroller.scrollTop = Math.max(0, i) * WHEEL_ROW_PX;
    paint();
  };

  const build = (): void => {
    const pad = (): HTMLElement => {
      const p = el('div', { className: 'model-wheel-pad' });
      p.style.height = `${WHEEL_ROW_PX * PAD_ROWS}px`;
      return p;
    };
    buttons = rows.map((r, i) => {
      const b = el('button', { className: 'model-wheel-row', type: 'button' } as Partial<HTMLButtonElement>);
      b.dataset.wheelRow = r.id;
      if (i === recentCount && recentCount > 0) b.setAttribute('data-wheel-first-other', '');
      const face = el('span', { className: 'model-wheel-face' });
      face.append(el('span', { className: 'model-wheel-name' }, r.label));
      if (r.place) {
        const tag = el('span', { className: 'model-wheel-tag' }, PLACE_TAG[r.place]);
        tag.setAttribute('data-wheel-place', r.place);
        face.append(tag);
      }
      b.append(face);
      b.addEventListener('click', () => {
        const top = i * WHEEL_ROW_PX;
        if (typeof scroller.scrollTo === 'function') scroller.scrollTo({ top, behavior: 'smooth' });
        else scroller.scrollTop = top;
        paint();
      });
      return b;
    });
    scroller.replaceChildren(pad(), ...buttons, pad());
  };

  // Align immediately to the already marked row, at most half a row away.
  // Animating could stop short again.
  const settle = (): void => {
    if (rows.length === 0) return;
    const target = indexAt() * WHEEL_ROW_PX;
    if (Math.abs(scroller.scrollTop - target) < 0.5) return;
    scroller.scrollTop = target;
    paint();
  };

  // Prefer `scrollend`. The frame-based fallback must not settle while a
  // finger remains on the wheel, even if the scroll position is unchanged.
  const endsItself = Reflect.has(scroller, 'onscrollend');
  scroller.addEventListener('scrollend', settle);
  let touches = 0;
  let watching = false;
  let quiet = 0;
  let last = 0;
  const watchForRest = (): void => {
    quiet = 0;
    if (endsItself || watching || typeof requestAnimationFrame !== 'function') return;
    watching = true;
    last = scroller.scrollTop;
    const tick = (): void => {
      const now = scroller.scrollTop;
      if (now !== last || touches > 0) quiet = 0;
      else quiet += 1;
      last = now;
      if (quiet < WHEEL_SETTLE_QUIET_FRAMES) {
        requestAnimationFrame(tick);
        return;
      }
      watching = false;
      settle();
    };
    requestAnimationFrame(tick);
  };
  const countTouches = (e: TouchEvent): void => {
    touches = e.touches.length;
    if (touches === 0) watchForRest();
  };
  scroller.addEventListener('touchstart', countTouches, { passive: true });
  scroller.addEventListener('touchend', countTouches, { passive: true });
  scroller.addEventListener('touchcancel', countTouches, { passive: true });

  let frame = false;
  scroller.addEventListener('scroll', () => {
    watchForRest();
    if (typeof requestAnimationFrame !== 'function') return paint();
    if (frame) return;
    frame = true;
    requestAnimationFrame(() => {
      frame = false;
      paint();
    });
  });

  const update = (next: WheelView): void => {
    if (next.recentCount === recentCount && sameRows(next.rows, rows)) return;
    const was = rows.length > 0 ? centredId() : undefined;
    rows = next.rows;
    recentCount = next.recentCount;
    build();
    centreOn(was !== undefined && rows.some((r) => r.id === was) ? was : next.opening);
  };

  rows = view.rows;
  recentCount = view.recentCount;
  build();
  slot.append(root);
  centreOn(view.opening);
  return { el: root, centredId, update };
}

function sameRows(a: readonly WheelEntry[], b: readonly WheelEntry[]): boolean {
  return a.length === b.length &&
    a.every((r, i) => {
      const o = b[i];
      return o !== undefined && r.id === o.id && r.label === o.label && r.place === o.place;
    });
}

/** The rounding helper avoids floating-point artifacts in CSS scale values. */
function round(n: number): number {
  return Math.round(n * 100) / 100;
}

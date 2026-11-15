/** The model wheel at launch: a snapping scroller, like a phone's time picker,
 *  whose middle band is the choice. Built once and patched: `update` with the
 *  same rows touches no node, so a render never resets a half-turned wheel.
 *
 *  The chosen model is read from `scrollTop` at the instant it is asked
 *  (`centredId`), never from a value stored when a scroll settles, so a launch
 *  tapped mid-turn sends the row the band shows at that moment.
 *
 *  The snap is CSS scroll-snap, and the wheel finishes it itself: when a turn
 *  ends off a row, the wheel is put on the nearest one, which is the row
 *  `centredId` already reports, so what a launch carries never changes.
 *  Measured in Playwright WebKit at iPhone metrics: after two arrow-key presses
 *  the wheel rested 5 to 7 px short of a row in 6 of 20 trials, and stayed
 *  there for 3 s until focus left it. */

import type { WheelEntry } from '../model/launch-models.js';
import { el } from './parts.js';

/** One row's height, and so the scroll distance between two rows. Every row
 *  is a whole touch target of this height. */
export const WHEEL_ROW_PX = 44;
/** Rows visible at once: the band and two either side of it. */
export const WHEEL_VISIBLE_ROWS = 5;
/** The tag at the right of an Ollama row. */
export const PLACE_TAG = { local: 'local', cloud: 'cloud' } as const;

/** Rows a row-shrink is counted over; beyond it every row is equally small. */
const SHRINK_ROWS = 3;
const SHRINK_PER_ROW = 0.06;
/** Rows above the first and below the last, so either end can reach the band. */
const PAD_ROWS = (WHEEL_VISIBLE_ROWS - 1) / 2;
/** Drawn frames without movement after which a wheel, in an engine that
 *  fires no `scrollend`, is taken to have stopped. Counted in frames, not
 *  time, so a page that draws nothing for a while is never read as at rest. */
export const WHEEL_SETTLE_QUIET_FRAMES = 8;

export interface WheelView {
  rows: readonly WheelEntry[];
  /** How many of `rows`, from the top, are recently used. */
  recentCount: number;
  /** The row to centre when the wheel is drawn. */
  opening?: string;
}

export interface Wheel {
  el: HTMLElement;
  /** The row in the band now, read from the scroll position when called. */
  centredId(): string | undefined;
  update(view: WheelView): void;
}

/** Appends a wheel to `slot`, then centres `view.opening`. */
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

  // A turn that has ended off a row is put on the nearest one: the row the
  // band already marks. Set rather than animated, so it cannot itself come to
  // rest off a row; the distance is at most half a row.
  const settle = (): void => {
    if (rows.length === 0) return;
    const target = indexAt() * WHEEL_ROW_PX;
    if (Math.abs(scroller.scrollTop - target) < 0.5) return;
    scroller.scrollTop = target;
    paint();
  };

  // Where the engine says when a scroll has ended, that is the moment.
  // Elsewhere the wheel watches drawn frames and settles once it has not
  // moved for `WHEEL_SETTLE_QUIET_FRAMES` of them, and never while a finger
  // is on it: a held finger is not a turn that has ended.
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

/** Two decimals, so a scale reads `0.94` rather than `0.9400000000000001`. */
function round(n: number): number {
  return Math.round(n * 100) / 100;
}

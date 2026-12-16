// Touch fingers for device stories, dispatched as pointer events inside the
// page or frame under test. A viewer runs in a sandboxed iframe, so `on` may
// be a Frame. Each finger's events go to the element at its landing point and
// stay with that element for the finger's life, as a browser does.
import type { Frame, Page } from 'playwright';

type Point = { x: number; y: number };
type Finger = { id: number; primary: boolean; from: Point; to: Point };

/** The pointer ids the fingers take, the first finger's first. WebKit gives
 *  the mouse id 1, and a tap leaves the mouse where it landed: a scroll under
 *  it then makes the engine send a real `pointermove` from there. A finger
 *  with the mouse's id is moved by that event. These ids are no pointer the
 *  engine makes. */
export const FINGER_IDS = [101, 102] as const;

// A finger's state lives in the target's window, so a story can do work
// between the steps of one gesture.
async function down(on: Page | Frame, fingers: Finger[]): Promise<void> {
  await on.evaluate((fingers) => {
    const w = window as unknown as { __fingers?: Map<number, Element> };
    const held = (w.__fingers ??= new Map());
    for (const f of fingers) {
      const el = document.elementFromPoint(f.from.x, f.from.y) ?? document.body;
      held.set(f.id, el);
      el.dispatchEvent(new PointerEvent('pointerdown', {
        clientX: f.from.x, clientY: f.from.y, pointerId: f.id, pointerType: 'touch', isPrimary: f.primary, bubbles: true, cancelable: true,
      }));
    }
  }, fingers);
}

// One step per animation frame: every finger a fraction `t` of the way.
async function move(on: Page | Frame, fingers: Finger[], t: number): Promise<void> {
  await on.evaluate(({ fingers, t }) => new Promise<void>((resolve) => {
    const held = (window as unknown as { __fingers: Map<number, Element> }).__fingers;
    requestAnimationFrame(() => {
      for (const f of fingers) {
        held.get(f.id)!.dispatchEvent(new PointerEvent('pointermove', {
          clientX: f.from.x + (f.to.x - f.from.x) * t, clientY: f.from.y + (f.to.y - f.from.y) * t,
          pointerId: f.id, pointerType: 'touch', isPrimary: f.primary, bubbles: true, cancelable: true,
        }));
      }
      resolve();
    });
  }), { fingers, t });
}

async function release(on: Page | Frame, f: Finger, type: 'pointerup' | 'pointercancel', isPrimary: boolean): Promise<void> {
  await on.evaluate(({ f, type, isPrimary }) => {
    const held = (window as unknown as { __fingers: Map<number, Element> }).__fingers;
    held.get(f.id)!.dispatchEvent(new PointerEvent(type, {
      clientX: f.to.x, clientY: f.to.y, pointerId: f.id, pointerType: 'touch', isPrimary, bubbles: true, cancelable: true,
    }));
    held.delete(f.id);
  }, { f, type, isPrimary });
}

// Two fingers 120 CSS px apart around `mid`, spread to `ratio` over `moves`
// moves, one frame each, then lifted (second finger first) or cancelled.
// `afterMove` runs after each move, given its number from 1.
export async function pinch(on: Page | Frame, opts: {
  mid: Point; ratio: number; moves: number; end: 'lift' | 'cancel';
  afterMove?: (step: number) => Promise<void>; betweenLifts?: () => Promise<void>;
}): Promise<void> {
  const apart = 120;
  const { mid, ratio } = opts;
  const first: Finger = { id: FINGER_IDS[0], primary: true, from: { x: mid.x - apart / 2, y: mid.y }, to: { x: mid.x - (apart * ratio) / 2, y: mid.y } };
  const second: Finger = { id: FINGER_IDS[1], primary: false, from: { x: mid.x + apart / 2, y: mid.y }, to: { x: mid.x + (apart * ratio) / 2, y: mid.y } };
  const fingers = [first, second];
  await down(on, fingers);
  for (let i = 1; i <= opts.moves; i += 1) {
    await move(on, fingers, i / opts.moves);
    await opts.afterMove?.(i);
  }
  if (opts.end === 'cancel') {
    await release(on, second, 'pointercancel', false);
    await release(on, first, 'pointercancel', true);
    return;
  }
  await release(on, second, 'pointerup', false);
  if (opts.betweenLifts) await opts.betweenLifts();
  await release(on, first, 'pointerup', true);
}

// One finger from `from`, moved `dy` px down over `moves` moves, then lifted.
export async function swipe(on: Page | Frame, opts: { from: Point; dy: number; moves: number }): Promise<void> {
  const finger: Finger = { id: FINGER_IDS[0], primary: true, from: opts.from, to: { x: opts.from.x, y: opts.from.y + opts.dy } };
  await down(on, [finger]);
  for (let i = 1; i <= opts.moves; i += 1) await move(on, [finger], i / opts.moves);
  await release(on, finger, 'pointerup', true);
}

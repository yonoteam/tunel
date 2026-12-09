import { trackPinch } from './pinch.js';

export const TEXT_ZOOM_MIN = 0.5;
export const TEXT_ZOOM_MAX = 3;

export function textZoomOf(target: HTMLElement): number {
  return Number(target.style.getPropertyValue('--text-zoom')) || 1;
}

const clampZoom = (z: number) => Math.max(TEXT_ZOOM_MIN, Math.min(TEXT_ZOOM_MAX, z));

/** The inline styles a pinch sets on the pane, cleared when it ends. */
const PINCH_STYLES = ['box-sizing', 'flex', 'width', 'height', 'margin-right', 'margin-bottom', 'transform', 'transform-origin'];

/** Install once on the node whose lifetime owns the scale. `holdAt` takes
 *  the point between the fingers as they land and returns the call that
 *  keeps the text there under it, given how many times larger the text now
 *  looks; by default it follows the element under the point.
 *
 *  The font size changes once, when the fingers lift: each new size costs a
 *  full measure of the text, so changing it on every move showed the pinch
 *  late and in visible jumps. While the fingers move, the pane holding the
 *  text is laid out at the width it will have at the new size and scaled to
 *  fit its own box, so the lines already break as they will, and its
 *  footprint stays the same for the bars around it. A width change at an
 *  unchanged size reuses the measured text and is cheap. */
export function installTextZoom(
  target: HTMLElement,
  holdAt?: (at: { x: number; y: number }) => ((k: number) => void) | null,
): void {
  let scale = textZoomOf(target);
  let next = scale;
  let hold: ((k: number) => void) | null = null;
  let pane: HTMLElement | null = null;
  let box = { w: 0, h: 0 };
  trackPinch(target, {
    begin(at) {
      next = scale;
      const scroller = scrollerAt(target, at);
      hold = holdAt?.(at) ?? holdUnder(scroller, at);
      pane = scroller;
      while (pane !== target && pane.parentElement !== target) pane = pane.parentElement!;
      box = { w: pane.offsetWidth, h: pane.offsetHeight };
    },
    move(ratio) {
      if (!pane) return;
      next = clampZoom(scale * ratio);
      const k = next / scale;
      const { w, h } = box;
      const style = pane.style;
      style.boxSizing = 'border-box';
      style.flex = 'none';
      style.width = `${w / k}px`;
      style.height = `${h / k}px`;
      style.marginRight = `${w - w / k}px`;
      style.marginBottom = `${h - h / k}px`;
      style.transformOrigin = '0 0';
      style.transform = `scale(${k})`;
      hold?.(k);
    },
    end() {
      for (const name of PINCH_STYLES) pane?.style.removeProperty(name);
      pane = null;
      const k = next / scale;
      scale = next;
      if (scale === 1) target.style.removeProperty('--text-zoom');
      else target.style.setProperty('--text-zoom', String(scale));
      hold?.(k);
      hold = null;
    },
  });
}

/** The element that scrolls the text under `at`, so zooming out shows the
 *  lines above and below rather than a smaller window. The outermost one: a code block or a table scrolls
 *  sideways inside the text, and CSS gives it a scrolling `overflow-y` too.
 *  Falls back to the target itself. */
function scrollerAt(target: HTMLElement, at: { x: number; y: number }): HTMLElement {
  const view = target.ownerDocument.defaultView;
  let found = target;
  let node = target.ownerDocument.elementFromPoint?.(at.x, at.y) ?? null;
  for (; node && node !== target && target.contains(node); node = node.parentElement) {
    const overflow = view?.getComputedStyle(node).overflowY;
    if (overflow === 'auto' || overflow === 'scroll') found = node as HTMLElement;
  }
  return found;
}

/** The text under the fingers as they land, kept under them while the
 *  lines re-wrap and once the size is set. Re-wrapping moves text
 *  unevenly, so this follows the element under the point rather than scaling
 *  the scroll offset. Between paragraphs there is none, and the nearest one
 *  at that height stands in. */
function holdUnder(scroller: HTMLElement, at: { x: number; y: number }): ((k: number) => void) | null {
  const under = scroller.ownerDocument.elementFromPoint?.(at.x, at.y) ?? null;
  const anchor = under && under !== scroller && scroller.contains(under) ? under : nearest(scroller, at.y);
  if (!anchor) return null;
  const before = anchor.getBoundingClientRect();
  // Clamped: beside the nearest element, its edge is held, since the gap
  // to it does not scale with the re-wrapped text.
  const within = before.height > 0 ? Math.max(0, Math.min(1, (at.y - before.top) / before.height)) : 0;
  return () => {
    const after = anchor.getBoundingClientRect();
    // The scroll is in the scroller's own pixels, which a pinch scales.
    const scaled = scroller.offsetHeight > 0 ? scroller.getBoundingClientRect().height / scroller.offsetHeight : 1;
    scroller.scrollTop += (after.top + within * after.height - at.y) / scaled;
  };
}

function nearest(scroller: HTMLElement, y: number): Element | null {
  let best: Element | null = null;
  let gap = Infinity;
  for (const child of scroller.children) {
    const r = child.getBoundingClientRect();
    const d = y < r.top ? r.top - y : y >= r.bottom ? y - r.bottom : 0;
    if (d < gap) { best = child; gap = d; }
  }
  return best;
}

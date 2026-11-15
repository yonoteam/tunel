/**
 * How full a resident's context is, drawn in its session header.
 *
 * A ring that fills in proportion with the numeral inside it, in the accent the
 * folder beside it uses, so the two controls read as one family. **One colour
 * at every level.** An earlier draft turned the ring amber near the harness's
 * own auto-compact threshold; that went with the colour change and is no loss,
 * because this app's rule is that state is never carried by colour alone — a
 * band saying something the numeral does not was always the weaker half. Where
 * the threshold matters it is said in words, in the sheet.
 *
 * A ring rather than a needle: at a thumb's width a needle is a few pixels of
 * line and its angle is unreadable, while a ring that fills is the same idiom
 * as a battery. The numeral is inside it, so nothing here depends on judging an
 * arc.
 *
 * **A dash is not a zero.** Nought is a confident claim about an almost-empty
 * context; "I have not been told" is a different fact and is drawn differently.
 */
import { el } from './parts.js';
import type { ModelRow } from './types.js';

const SVG_NS = 'http://www.w3.org/2000/svg';

/** The ring's geometry, in the 36-unit box the glyph is drawn in.
 *
 *  `R` and `STROKE` are read by `ratioTargets` below as well as by the drawing,
 *  so the folder can be sized against the ring rather than against a number
 *  copied out of it. */
const R = 15;
const STROKE = 3;
const CIRCUMFERENCE = 2 * Math.PI * R;
/** The rendered size of the ring's own box. The button around it is larger. */
const RING_PX = 34;

/** The ring's visible diameter in px, outer edge to outer edge — stroke
 *  included, because that is the extent a person sees. */
export function ringOuterPx(): number {
  return (RING_PX * (2 * R + STROKE)) / 36;
}

function circle(stroke: string, dash?: string): SVGCircleElement {
  const c = document.createElementNS(SVG_NS, 'circle');
  c.setAttribute('cx', '18');
  c.setAttribute('cy', '18');
  c.setAttribute('r', String(R));
  c.setAttribute('fill', 'none');
  c.setAttribute('stroke', stroke);
  c.setAttribute('stroke-width', String(STROKE));
  if (dash) c.setAttribute('stroke-dasharray', dash);
  return c;
}

/** Why the gauge has no number to show.
 *
 *  Two causes, and they get two different sentences. Explaining one with the
 *  other is a confident wrong answer, which is the whole reason the wire keeps
 *  `context_used` separable from `context_window`. */
export type NoNumber = 'not-reported' | 'no-window';

export function noNumberReason(row: ModelRow | undefined): NoNumber | null {
  if (row?.context_pct !== undefined) return null;
  // The harness said what it had used and could not say against what.
  if (row?.context_used !== undefined) return 'no-window';
  return 'not-reported';
}

/** The ring itself: a 34px glyph that fills in proportion with the numeral
 *  inside it, or a dashed empty ring with a dash where there is no number.
 *
 *  Drawn here once and used twice — by the context gauge below, and by the
 *  Weekly limits rows in Settings, which the operator asked to look like this
 *  one. Decorative to assistive technology (`aria-hidden`): each user puts
 *  the figure into its own label, because only the user knows what it is a
 *  percentage *of*. */
export function ringGlyph(pct: number | undefined): SVGElement {
  const known = pct !== undefined;
  const svg = document.createElementNS(SVG_NS, 'svg');
  svg.setAttribute('width', String(RING_PX));
  svg.setAttribute('height', String(RING_PX));
  svg.setAttribute('viewBox', '0 0 36 36');
  svg.setAttribute('aria-hidden', 'true');

  if (known) {
    svg.appendChild(circle('var(--line-2)'));
    // Clamped only for the drawing. A ring cannot show more than a full turn,
    // but the numeral still says the real figure — the harness documents its
    // own percentage as "0-100+", and a session past its window is exactly
    // when the operator most needs the true number.
    const filled = (CIRCUMFERENCE * Math.min(pct, 100)) / 100;
    const arc = circle('var(--accent)', `${filled.toFixed(1)} ${(CIRCUMFERENCE - filled).toFixed(1)}`);
    arc.setAttribute('stroke-linecap', 'round');
    arc.setAttribute('transform', 'rotate(-90 18 18)');
    svg.appendChild(arc);
  } else {
    // Dashed and empty: it reads as "nothing here to report" rather than as a
    // ring that happens to be at zero.
    svg.appendChild(circle('var(--line-2)', '3 4'));
  }

  const text = document.createElementNS(SVG_NS, 'text');
  text.setAttribute('x', '18');
  text.setAttribute('y', '18');
  text.setAttribute('text-anchor', 'middle');
  text.setAttribute('dominant-baseline', 'central');
  text.setAttribute('font-size', '11.5');
  text.setAttribute('font-weight', '700');
  text.setAttribute('fill', known ? 'var(--ink)' : 'var(--muted)');
  text.textContent = known ? String(pct) : '–';
  svg.appendChild(text);
  return svg;
}

/** The gauge, as a real `<button>`.
 *
 *  Native rather than a `div` with a listener because `assertTargets` selects
 *  `button, input, a[href], summary, [role="button"], [data-tap]` and silently
 *  measures nothing else — a control it cannot see is a control whose touch
 *  target nothing checks. */
export function contextGauge(
  modelId: string,
  row: ModelRow | undefined,
  onTap: (modelId: string) => void,
  canCompact = true,
): HTMLElement {
  const pct = row?.context_pct;
  const known = pct !== undefined;
  const btn = el('button', { className: 'ctx-gauge' }) as HTMLButtonElement;
  btn.setAttribute('data-context-gauge', modelId);
  // The value in the DOM, so a test reads what was drawn rather than matching
  // on the numeral's text.
  btn.setAttribute('data-context-pct', known ? String(pct) : 'none');
  if (!known) btn.setAttribute('data-context-unknown', noNumberReason(row) ?? 'not-reported');
  btn.setAttribute(
    'aria-label',
    known
      ? `Context ${pct}% used${canCompact ? '. Compact this conversation' : ''}`
      : `Context not reported${canCompact ? '. Compact this conversation' : ''}`,
  );
  btn.style.cssText =
    'display:inline-flex;align-items:center;justify-content:center;'
    + 'flex:none;width:44px;height:44px;border-radius:11px;'
    + 'margin-left:auto;margin-right:2px;color:var(--accent);';

  btn.appendChild(ringGlyph(pct));
  btn.addEventListener('click', () => onTap(modelId));
  return btn;
}

/** The folder glyph's box, sized so its own closed outline stands 95% as tall
 *  as the ring beside it — the operator's own ask, and measured rather than
 *  judged.
 *
 *  The folder path's ink occupies only 13.5 of its 24-unit viewBox vertically,
 *  so sizing the *box* against the ring draws a folder far smaller than it. The
 *  box is cropped to the ink instead, and the box is then sized directly.
 *
 *  **The stroke has to come down as the box goes up.** Scaling a viewBox scales
 *  its stroke with it: the first attempt at this hit 95% on height while
 *  drawing a visibly bolder folder, which read as *larger* than the ring rather
 *  than equal to it. These two numbers together put the folder's stroke within
 *  a hundredth of a pixel of the ring's. */
export const FOLDER_VIEWBOX = '2 5 20 15.5';
export const FOLDER_STROKE = 1.43;

/** The folder box's height and width in px, derived from the ring rather than
 *  written down beside it — the ratio is what was asked for, and the sizes are
 *  an implementation of it. */
export function folderBoxPx(): { width: number; height: number } {
  // The ink spans 13.5 units of the 15.5-unit cropped box, plus the stroke.
  const inkUnits = 13.5 + FOLDER_STROKE;
  const boxUnits = 15.5;
  const height = (0.95 * ringOuterPx() * boxUnits) / inkUnits;
  return { width: (height * 20) / boxUnits, height };
}

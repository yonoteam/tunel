/**
 * Use the folder's accent color at every context level. State must not depend
 * on color alone, so the sheet describes automatic compaction thresholds in
 * words. A filling ring is readable at thumb size, where a needle's angle is
 * difficult to judge. Include a numeral so reading usage does not require
 * estimating an arc. Display missing readings as a dash, distinct from zero.
 */
import { el } from './parts.js';
import type { ModelRow } from './types.js';

const SVG_NS = 'http://www.w3.org/2000/svg';

/** Geometry in the 36-unit viewBox. Use it for both drawing and folder sizing
 *  through `ringOuterPx`, rather than copying dimensions. */
const R = 15;
const STROKE = 3;
const CIRCUMFERENCE = 2 * Math.PI * R;
/** Glyph box size in pixels, excluding the larger button target. */
const RING_PX = 34;

/** The outer ring size includes the stroke when comparing visible ring and folder sizes in pixels. */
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

/** Missing usage and a missing window size require different explanations.
 *  The wire reports `context_used` separately from `context_window`. */
export type NoNumber = 'not-reported' | 'no-window';

export function noNumberReason(row: ModelRow | undefined): NoNumber | null {
  if (row?.context_pct !== undefined) return null;
  if (row?.context_used !== undefined) return 'no-window';
  return 'not-reported';
}

/** The ring glyph is shared with Weekly limits for the requested consistent appearance.
 *  Callers must include the figure and its meaning in an accessible label:
 *  the glyph is decorative and hidden from assistive technology. */
export function ringGlyph(pct: number | undefined): SVGElement {
  const known = pct !== undefined;
  const svg = document.createElementNS(SVG_NS, 'svg');
  svg.setAttribute('width', String(RING_PX));
  svg.setAttribute('height', String(RING_PX));
  svg.setAttribute('viewBox', '0 0 36 36');
  svg.setAttribute('aria-hidden', 'true');

  if (known) {
    svg.appendChild(circle('var(--line-2)'));
    // Clamp only the arc. The harness permits "0-100+", so keep the actual
    // numeral to reveal context usage beyond the window.
    const filled = (CIRCUMFERENCE * Math.min(pct, 100)) / 100;
    const arc = circle('var(--accent)', `${filled.toFixed(1)} ${(CIRCUMFERENCE - filled).toFixed(1)}`);
    arc.setAttribute('stroke-linecap', 'round');
    arc.setAttribute('transform', 'rotate(-90 18 18)');
    svg.appendChild(arc);
  } else {
    // Distinguish missing data from zero usage.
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

/** The context gauge uses a native button so `assertTargets` measures this control. A plain div
 *  with a listener is outside its selectors and would escape touch-target checks. */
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
  // Expose the rendered value for tests without parsing the numeral's text.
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

/** Size the folder's visible outline to the requested 95% of the ring height.
 *  Its ink occupies only 13.5 of the original 24 viewBox units vertically, so
 *  crop the box before sizing. Reduce stroke width as the box grows: viewBox
 *  scaling also scales the stroke, and a bolder folder appeared too large even
 *  at the correct height. These values match stroke widths within 0.01px. */
export const FOLDER_VIEWBOX = '2 5 20 15.5';
export const FOLDER_STROKE = 1.43;

/** Derive pixel dimensions from the ring to preserve the requested size ratio. */
export function folderBoxPx(): { width: number; height: number } {
  // The ink spans 13.5 units of the 15.5-unit cropped box, plus the stroke.
  const inkUnits = 13.5 + FOLDER_STROKE;
  const boxUnits = 15.5;
  const height = (0.95 * ringOuterPx() * boxUnits) / inkUnits;
  return { width: (height * 20) / boxUnits, height };
}

/** The thinking gears: two gears that turn while the model thinks, drawn just
 *  above the message box at its right.
 *
 *  They mesh. Both gears are cut with one tooth size (`MODULE_PX`), so a pitch
 *  radius is half the module times the tooth count, the centres sit exactly
 *  the sum of the two pitch radii apart, and each turns at the speed that keeps
 *  the teeth rolling on one another: the big gear's 8 teeth to the small one's
 *  6 is one turn every 2.4 s to one every 1.8 s. The small gear starts half a
 *  tooth round, so a tooth of one faces a gap of the other along the line of
 *  centres and the two never pass through each other. A test turns them
 *  through a whole cycle and checks exactly that (`test/views/gears.test.ts`).
 *
 *  The turning itself is CSS (`.thinking-gears`, app.css), rotating each svg
 *  about its own centre; this file decides only where things are, so the
 *  geometry and the drawing cannot disagree. */

const SVG_NS = 'http://www.w3.org/2000/svg';

/** One tooth's size, in CSS pixels: the circular pitch is `π × MODULE_PX`. */
export const MODULE_PX = 3;

export interface GearSpec {
  readonly teeth: number;
  /** Seconds per turn. */
  readonly periodS: number;
  /** +1 turns clockwise on screen, -1 anticlockwise. */
  readonly direction: 1 | -1;
}

export const BIG_GEAR: GearSpec = { teeth: 8, periodS: 2.4, direction: 1 };
export const SMALL_GEAR: GearSpec = { teeth: 6, periodS: 1.8, direction: -1 };

/** Tooth height above and below the pitch circle, as fractions of the module.
 *  The dedendum is deeper than the addendum, so a tip never touches the
 *  bottom of the gap it turns through. */
const ADDENDUM = 0.6;
const DEDENDUM = 0.85;
/** Half a tooth's angular width at its root and at its tip, as fractions of
 *  one tooth's pitch angle. At the pitch circle a tooth is a little under half
 *  a pitch wide, which leaves the gap a little wider than the tooth that turns
 *  through it. */
const ROOT_HALF = 0.31;
const TIP_HALF = 0.17;

/** The direction from the big gear's centre to the small one's, in radians on
 *  screen (y grows downwards): the small gear sits up and to the right. */
const LINE_OF_CENTRES = -0.42;

export const pitchRadius = (g: GearSpec): number => (MODULE_PX * g.teeth) / 2;
export const tipRadius = (g: GearSpec): number => pitchRadius(g) + ADDENDUM * MODULE_PX;
const rootRadius = (g: GearSpec): number => pitchRadius(g) - DEDENDUM * MODULE_PX;

export interface Point { x: number; y: number }

/** Where each gear's centre is inside the indicator's box, and how big the box
 *  is. Centres are `pitchRadius(big) + pitchRadius(small)` apart. */
export function gearLayout(): { big: Point; small: Point; width: number; height: number } {
  const distance = pitchRadius(BIG_GEAR) + pitchRadius(SMALL_GEAR);
  const rBig = tipRadius(BIG_GEAR);
  const rSmall = tipRadius(SMALL_GEAR);
  const dx = distance * Math.cos(LINE_OF_CENTRES);
  const dy = distance * Math.sin(LINE_OF_CENTRES);
  const top = Math.min(-rBig, dy - rSmall);
  const bottom = Math.max(rBig, dy + rSmall);
  const big = { x: rBig, y: -top };
  return {
    big,
    small: { x: big.x + dx, y: big.y + dy },
    width: Math.max(rBig * 2, rBig + dx + rSmall),
    height: bottom - top,
  };
}

/** The angle, in radians, at which tooth 0 is centred before any turning.
 *  The big gear points a tooth along the line of centres; the small gear,
 *  looking back along it, points a gap: half a tooth round from a tooth. */
export function startAngle(g: GearSpec): number {
  if (g === BIG_GEAR) return LINE_OF_CENTRES;
  return LINE_OF_CENTRES + Math.PI + Math.PI / g.teeth;
}

/** A gear's outline about its own centre, turned to its start angle. */
export function gearOutline(g: GearSpec): Point[] {
  const pitch = (2 * Math.PI) / g.teeth;
  const r = rootRadius(g);
  const R = tipRadius(g);
  const pts: Point[] = [];
  const at = (a: number, rad: number) => pts.push({ x: Math.cos(a) * rad, y: Math.sin(a) * rad });
  for (let k = 0; k < g.teeth; k += 1) {
    const c = startAngle(g) + k * pitch;
    at(c - ROOT_HALF * pitch, r);
    at(c - TIP_HALF * pitch, R);
    at(c + TIP_HALF * pitch, R);
    at(c + ROOT_HALF * pitch, r);
  }
  return pts;
}

function gearSvg(g: GearSpec, className: string, centre: Point): SVGSVGElement {
  const R = tipRadius(g);
  const svg = document.createElementNS(SVG_NS, 'svg');
  svg.setAttribute('class', className);
  svg.setAttribute('aria-hidden', 'true');
  svg.setAttribute('viewBox', `${-R} ${-R} ${2 * R} ${2 * R}`);
  svg.setAttribute('width', String(2 * R));
  svg.setAttribute('height', String(2 * R));
  svg.style.cssText = `position:absolute;left:${(centre.x - R).toFixed(2)}px;top:${(centre.y - R).toFixed(2)}px;`
    + `width:${(2 * R).toFixed(2)}px;height:${(2 * R).toFixed(2)}px;`;
  // One path, the outline and the axle hole, filled even-odd: the hole is a
  // real hole and shows whatever is behind it, in either theme.
  const h = (rootRadius(g) * 0.42).toFixed(3);
  const outline = gearOutline(g).map((p, i) => `${i === 0 ? 'M' : 'L'}${p.x.toFixed(3)},${p.y.toFixed(3)}`).join('');
  const path = document.createElementNS(SVG_NS, 'path');
  path.setAttribute('d', `${outline}Z M${h},0 A${h},${h} 0 1 0 -${h},0 A${h},${h} 0 1 0 ${h},0 Z`);
  path.setAttribute('fill-rule', 'evenodd');
  svg.append(path);
  return svg;
}

/** The indicator, hidden: shown while the model thinks (`refreshThinking`,
 *  session.ts). A status region labelled "Thinking", on the assumption that a
 *  screen reader announces the label when the region appears rather than
 *  describing two pictures. That is unmeasured: no screen reader has been run
 *  against it. */
export function thinkingGears(): HTMLElement {
  const layout = gearLayout();
  const wrap = document.createElement('div');
  wrap.className = 'thinking-gears';
  wrap.setAttribute('data-thinking', '');
  wrap.setAttribute('role', 'status');
  wrap.setAttribute('aria-label', 'Thinking');
  wrap.hidden = true;
  wrap.style.width = `${layout.width.toFixed(2)}px`;
  wrap.style.height = `${layout.height.toFixed(2)}px`;
  wrap.append(gearSvg(BIG_GEAR, 'gear gear--big', layout.big), gearSvg(SMALL_GEAR, 'gear gear--small', layout.small));
  return wrap;
}

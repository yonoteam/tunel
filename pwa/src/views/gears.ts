/** The gear module keeps geometry and drawing together. Both gears use `MODULE_PX` for
 *  tooth size, with pitch radius equal to half the module times the tooth count.
 *  Separate centres by the sum of pitch radii and use periods proportional to
 *  tooth counts. Offset the small gear by half a tooth so teeth face gaps.
 *  The cycle test in `test/views/gears.test.ts` checks for intersections.
 *  CSS in `.thinking-gears` rotates each SVG about its own centre. */

const SVG_NS = 'http://www.w3.org/2000/svg';

/** One tooth's size, in CSS pixels: the circular pitch is `π × MODULE_PX`. */
export const MODULE_PX = 3;

export interface GearSpec {
  readonly teeth: number;
  /** Seconds per turn. */
  readonly periodS: number;
  /** Positive one turns clockwise on screen, negative one anticlockwise. */
  readonly direction: 1 | -1;
}

export const BIG_GEAR: GearSpec = { teeth: 8, periodS: 2.4, direction: 1 };
export const SMALL_GEAR: GearSpec = { teeth: 6, periodS: 1.8, direction: -1 };

/** Tooth heights as fractions of the module. A deeper dedendum leaves clearance
 *  between each tooth tip and the bottom of the opposite gap. */
const ADDENDUM = 0.6;
const DEDENDUM = 0.85;
/** Half-widths at root and tip, as fractions of the tooth pitch angle. Keep
 *  teeth narrower than gaps at the pitch circle to provide clearance. */
const ROOT_HALF = 0.31;
const TIP_HALF = 0.17;

/** The direction from the big gear's centre to the small one's, in radians on
 *  screen (y grows downwards): the small gear sits up and to the right. */
const LINE_OF_CENTRES = -0.42;

export const pitchRadius = (g: GearSpec): number => (MODULE_PX * g.teeth) / 2;
export const tipRadius = (g: GearSpec): number => pitchRadius(g) + ADDENDUM * MODULE_PX;
const rootRadius = (g: GearSpec): number => pitchRadius(g) - DEDENDUM * MODULE_PX;

export interface Point { x: number; y: number }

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

/** Initial angle of tooth 0 in radians. Align a big-gear tooth with a small-gear
 *  gap along the line of centres to avoid intersection. */
export function startAngle(g: GearSpec): number {
  if (g === BIG_GEAR) return LINE_OF_CENTRES;
  return LINE_OF_CENTRES + Math.PI + Math.PI / g.teeth;
}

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
  // Even-odd fill keeps the axle hole transparent in either theme.
  const h = (rootRadius(g) * 0.42).toFixed(3);
  const outline = gearOutline(g).map((p, i) => `${i === 0 ? 'M' : 'L'}${p.x.toFixed(3)},${p.y.toFixed(3)}`).join('');
  const path = document.createElementNS(SVG_NS, 'path');
  path.setAttribute('d', `${outline}Z M${h},0 A${h},${h} 0 1 0 -${h},0 A${h},${h} 0 1 0 ${h},0 Z`);
  path.setAttribute('fill-rule', 'evenodd');
  svg.append(path);
  return svg;
}

/** The session's `refreshThinking` shows this initially hidden indicator.
 *  Label the status region instead of describing two pictures. Announcement
 *  of the label when shown has not been measured with a screen reader. */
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

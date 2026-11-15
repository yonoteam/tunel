// @vitest-environment jsdom
//
// Operator, on the look of the thinking gears: "Approve, mesh the gears" —
// the teeth interlock and never pass through each other while they turn.
import { test, expect } from 'vitest';
import { readFileSync } from 'node:fs';
import {
  BIG_GEAR, SMALL_GEAR, gearLayout, gearOutline, pitchRadius, tipRadius, thinkingGears, type GearSpec, type Point,
} from '../../src/views/gears.js';

/** A gear's outline on screen `t` seconds into the animation. */
function placed(g: GearSpec, centre: Point, t: number): Point[] {
  const a = g.direction * 2 * Math.PI * (t / g.periodS);
  const [c, s] = [Math.cos(a), Math.sin(a)];
  return gearOutline(g).map((p) => ({ x: centre.x + p.x * c - p.y * s, y: centre.y + p.x * s + p.y * c }));
}

function cross(o: Point, a: Point, b: Point): number {
  return (a.x - o.x) * (b.y - o.y) - (a.y - o.y) * (b.x - o.x);
}
function segmentsCross(p1: Point, p2: Point, q1: Point, q2: Point): boolean {
  const d1 = cross(q1, q2, p1); const d2 = cross(q1, q2, p2);
  const d3 = cross(p1, p2, q1); const d4 = cross(p1, p2, q2);
  return ((d1 > 0) !== (d2 > 0)) && ((d3 > 0) !== (d4 > 0));
}
function inside(p: Point, poly: Point[]): boolean {
  let hit = false;
  for (let i = 0, j = poly.length - 1; i < poly.length; j = i, i += 1) {
    const a = poly[i]!; const b = poly[j]!;
    if ((a.y > p.y) !== (b.y > p.y) && p.x < ((b.x - a.x) * (p.y - a.y)) / (b.y - a.y) + a.x) hit = !hit;
  }
  return hit;
}
function overlap(a: Point[], b: Point[]): boolean {
  for (let i = 0; i < a.length; i += 1) {
    for (let j = 0; j < b.length; j += 1) {
      if (segmentsCross(a[i]!, a[(i + 1) % a.length]!, b[j]!, b[(j + 1) % b.length]!)) return true;
    }
  }
  return inside(a[0]!, b) || inside(b[0]!, a);
}

test('the two gears are cut to one tooth size and turn at the tooth ratio', () => {
  expect(BIG_GEAR.teeth).toBe(8);
  expect(SMALL_GEAR.teeth).toBe(6);
  expect(BIG_GEAR.periodS).toBe(2.4);
  expect(SMALL_GEAR.periodS).toBe(1.8);
  expect(BIG_GEAR.direction).toBe(-SMALL_GEAR.direction);
  // Teeth per second past the contact point are the same on both.
  expect(BIG_GEAR.teeth / BIG_GEAR.periodS).toBeCloseTo(SMALL_GEAR.teeth / SMALL_GEAR.periodS, 12);
  expect(pitchRadius(BIG_GEAR) / BIG_GEAR.teeth).toBeCloseTo(pitchRadius(SMALL_GEAR) / SMALL_GEAR.teeth, 12);
});

test('the centres are the sum of the pitch radii apart, so the teeth interlock', () => {
  const { big, small } = gearLayout();
  const distance = Math.hypot(small.x - big.x, small.y - big.y);
  expect(distance).toBeCloseTo(pitchRadius(BIG_GEAR) + pitchRadius(SMALL_GEAR), 9);
  // Each tip reaches past the other gear's tip circle: they mesh, not touch.
  expect(distance).toBeLessThan(tipRadius(BIG_GEAR) + tipRadius(SMALL_GEAR) - 2);
});

test('turning through a whole cycle, the teeth never pass through each other', () => {
  const { big, small } = gearLayout();
  // 7.2 s brings both back to where they started (3 big turns, 4 small).
  for (let step = 0; step < 1440; step += 1) {
    const t = (7.2 * step) / 1440;
    expect(overlap(placed(BIG_GEAR, big, t), placed(SMALL_GEAR, small, t)), `overlap at t=${t.toFixed(3)}s`).toBe(false);
  }
});

test('the indicator box holds both gears whole', () => {
  const { big, small, width, height } = gearLayout();
  for (const [g, c] of [[BIG_GEAR, big], [SMALL_GEAR, small]] as const) {
    expect(c.x - tipRadius(g)).toBeGreaterThanOrEqual(-1e-9);
    expect(c.y - tipRadius(g)).toBeGreaterThanOrEqual(-1e-9);
    expect(c.x + tipRadius(g)).toBeLessThanOrEqual(width + 1e-9);
    expect(c.y + tipRadius(g)).toBeLessThanOrEqual(height + 1e-9);
  }
});

test('the stylesheet turns each gear at its own period and direction, and stops for reduced motion', () => {
  const css = readFileSync('./public/app.css', 'utf8');
  expect(css).toMatch(/\.thinking-gears \.gear--big\{[^}]*animation:tg-cw 2\.4s linear infinite/);
  expect(css).toMatch(/\.thinking-gears \.gear--small\{[^}]*animation:tg-ccw 1\.8s linear infinite/);
  expect(css).toMatch(/@media \(prefers-reduced-motion: ?reduce\)\{\s*\.thinking-gears \.gear\{animation:none;?\}/);
  expect(css).toContain('[data-thinking][hidden]{display:none');
  const gears = thinkingGears();
  expect(gears.querySelector('.gear--big')).not.toBeNull();
  expect(gears.querySelector('.gear--small')).not.toBeNull();
});

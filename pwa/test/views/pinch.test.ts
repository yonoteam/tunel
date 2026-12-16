// @vitest-environment jsdom
import { test, expect, vi } from 'vitest';
import { trackPinch, PINCH_EVENT, type PinchDetail } from '../../src/views/pinch.js';
import { fingersOn } from '../helpers/fingers.js';

function setup() {
  const target = document.createElement('div');
  const on = { begin: vi.fn(), move: vi.fn(), end: vi.fn(), cancel: vi.fn() };
  trackPinch(target, on);
  const reports: PinchDetail[] = [];
  target.addEventListener(PINCH_EVENT, (e) => reports.push((e as CustomEvent<PinchDetail>).detail));
  return { on, reports, finger: fingersOn(target) };
}

// Mutation: `pointercancel` calls `end`.
test('a cancelled pinch calls cancel, not end', () => {
  const { on, reports, finger } = setup();
  finger('pointerdown', 1, 0, 0, true); finger('pointerdown', 2, 100);
  finger('pointermove', 2, 175);
  finger('pointercancel', 2, 175); finger('pointercancel', 1, 0);
  expect(on.cancel).toHaveBeenCalledTimes(1);
  expect(on.end).not.toHaveBeenCalled();
  expect(reports.map((r) => r.phase)).toEqual(['start', 'cancel']);
});

// Mutation: the primary down clears the map without cancelling the pinch.
test('a primary pointerdown cancels a pinch whose lifts were lost', () => {
  const { on, reports, finger } = setup();
  finger('pointerdown', 1, 0, 0, true); finger('pointerdown', 2, 100);
  finger('pointermove', 2, 150); finger('pointermove', 2, 200);
  expect(on.move).toHaveBeenCalledTimes(2);
  finger('pointerdown', 3, 50, 0, true); finger('pointermove', 3, 80);
  expect(on.cancel).toHaveBeenCalledTimes(1);
  expect(reports.map((r) => r.phase)).toEqual(['start', 'cancel']);
  expect(on.move).toHaveBeenCalledTimes(2);
  expect(on.end).not.toHaveBeenCalled();
});

// Mutation: the primary down does not clear the map.
test('a primary pointerdown forgets a finger that never lifted', () => {
  const { on, finger } = setup();
  finger('pointerdown', 1, 0, 0, true); finger('pointerdown', 2, 100);
  finger('pointerup', 1, 0);
  expect(on.end).toHaveBeenCalledTimes(1);
  // Finger 2's lift never reached the tracker.
  finger('pointerdown', 3, 200, 0, true); finger('pointerdown', 4, 300);
  expect(on.begin).toHaveBeenCalledTimes(2);
  expect(on.begin).toHaveBeenLastCalledWith({ x: 250, y: 0 });
});

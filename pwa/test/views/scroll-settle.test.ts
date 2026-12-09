// @vitest-environment jsdom
import { expect, test, vi } from 'vitest';
import { observeScrollSettlement } from '../../src/views/scroll-settle.js';

function setup(native: boolean) {
  const pane = document.createElement('div');
  let top = 0;
  Object.defineProperties(pane, {
    scrollHeight: { value: 500 },
    clientHeight: { value: 100 },
    scrollTop: { get: () => top, set: (wanted: number) => { top = Math.min(wanted, 400); } },
  });
  const control = observeScrollSettlement(pane, () => {}, native);
  return { pane, control };
}

function touch(pane: HTMLElement, type: string, count: number) {
  const e = new Event(type);
  Object.defineProperty(e, 'touches', { value: { length: count } });
  pane.dispatchEvent(e);
}

test('the first pin and clamped write echoes keep a never-scrolled pane settled', () => {
  const { pane, control } = setup(true);
  try {
    expect(control.write(500)).toBe(true);
    expect(pane.scrollTop).toBe(400);
    pane.dispatchEvent(new Event('scroll'));
    expect(control.write(300)).toBe(true);
  } finally { control.close(); }
});

test('native scrollend, quiet, range and no contact must all agree', () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'performance'] });
  const { pane, control } = setup(true);
  try {
    pane.scrollTop = -10;
    pane.dispatchEvent(new Event('scroll'));
    pane.dispatchEvent(new Event('scrollend'));
    vi.advanceTimersByTime(150);
    expect(control.write(200)).toBe(false);
    pane.scrollTop = 0;
    pane.dispatchEvent(new Event('scroll'));
    vi.advanceTimersByTime(150);
    expect(control.write(200)).toBe(false);
    touch(pane, 'touchstart', 1);
    pane.dispatchEvent(new Event('scrollend'));
    vi.advanceTimersByTime(150);
    expect(control.write(200)).toBe(false);
    touch(pane, 'touchend', 0);
    vi.advanceTimersByTime(149);
    expect(control.write(200)).toBe(false);
    vi.advanceTimersByTime(1);
    expect(control.write(200)).toBe(true);
  } finally { control.close(); vi.useRealTimers(); }
});

test('the quiet-frame fallback can settle without native scrollend', () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'requestAnimationFrame', 'cancelAnimationFrame', 'performance'] });
  const { pane, control } = setup(false);
  try {
    pane.scrollTop = 10;
    pane.dispatchEvent(new Event('scroll'));
    vi.advanceTimersByTime(149);
    expect(control.write(200)).toBe(false);
    vi.advanceTimersByTime(1);
    expect(control.write(200)).toBe(true);
  } finally { control.close(); vi.useRealTimers(); }
});

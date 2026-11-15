// @vitest-environment jsdom
import { test, expect } from 'vitest';
import { relativeTime, clockTime, statePill, assertTargets, el, shortDir, metaLine } from '../../src/views/parts.js';

const NOW = 1_700_000_000_000;

test('relative time reads the way a person would say it', () => {
  expect(relativeTime(NOW, NOW)).toBe('just now');
  expect(relativeTime(NOW - 8_000, NOW)).toBe('8 seconds ago');
  expect(relativeTime(NOW - 60_000, NOW)).toBe('1 minute ago');
  expect(relativeTime(NOW - 4 * 60_000, NOW)).toBe('4 minutes ago');
  expect(relativeTime(NOW - 2 * 3_600_000, NOW)).toBe('2 hours ago');
  expect(relativeTime(NOW - 26 * 3_600_000, NOW)).toBe('yesterday');
  expect(relativeTime(NOW - 3 * 86_400_000, NOW)).toBe('3 days ago');
});

test('a future timestamp does not read as negative', () => {
  // Server and phone clocks disagree. "in -3 seconds" is worse than "just now".
  expect(relativeTime(NOW + 5_000, NOW)).toBe('just now');
});

// Built from local wall-clock components (year, month, day, hour, minute)
// rather than an epoch constant, so the round trip through clockTime() is
// exact no matter what zone the test happens to run in — the timestamp
// already means "09:05 local" wherever that is.
test('clockTime renders a zero-padded HH:MM in local time', () => {
  const ts = new Date(2026, 0, 1, 9, 5).getTime();
  expect(clockTime(ts)).toBe('09:05');
});

test('clockTime zero-pads a single-digit hour and minute', () => {
  const ts = new Date(2026, 0, 1, 0, 3).getTime();
  expect(clockTime(ts)).toBe('00:03');
});

test('state is carried by more than colour', () => {
  const running = statePill('running');
  const stopped = statePill('stopped');
  expect(running.textContent).toContain('Running');
  expect(stopped.textContent).toContain('Stopped');
  // A filled dot vs a hollow ring, so the two differ without colour vision.
  expect(running.querySelector('.dot:not(.is-hollow)')).toBeTruthy();
  expect(stopped.querySelector('.dot.is-hollow')).toBeTruthy();
});

test('assertTargets names controls that are too small to hit', () => {
  const root = document.createElement('div');
  const small = el('button', {}, 'tiny');
  Object.defineProperty(small, 'getBoundingClientRect', {
    value: () => ({ width: 20, height: 20, top: 0, left: 0, right: 20, bottom: 20 }),
  });
  root.appendChild(small);
  expect(assertTargets(root)).toHaveLength(1);
});

// A tool disclosure's <summary> is a real tappable control — the
// most-tapped one on the trace screen — and was previously invisible to
// this gate entirely, which is how it shipped at roughly 39px.
test('assertTargets also measures a tool disclosure\'s <summary>', () => {
  const root = document.createElement('div');
  const details = document.createElement('details');
  const summary = el('summary', {}, 'Bash');
  Object.defineProperty(summary, 'getBoundingClientRect', {
    value: () => ({ width: 200, height: 39, top: 0, left: 0, right: 200, bottom: 39 }),
  });
  details.appendChild(summary);
  root.appendChild(details);
  const bad = assertTargets(root);
  expect(bad).toHaveLength(1);
  expect(bad[0]).toContain('39');
});

/** A control's measured box, for a gate whose whole subject is geometry. */
function rect(el: Element, box: { height: number; left?: number; width?: number }): void {
  const left = box.left ?? 0;
  const width = box.width ?? 200;
  Object.defineProperty(el, 'getBoundingClientRect', {
    value: () => ({
      width, height: box.height, top: 0, left, right: left + width, bottom: box.height,
    }),
  });
}

// The `measured` flag is what separates the two callers. Under jsdom every
// measurement is zero, so a gate that read zero as a failure would fail every
// control on every screen; in the Chromium harness zero means the control is
// not there at all, which is the worst version of the defect this gate exists
// for, not an exemption from it.
test('a control collapsed to no height passes unmeasured and fails measured', () => {
  const root = document.createElement('div');
  rect(root, { height: 800, left: 0, width: 390 });
  const collapsed = el('button', {}, 'invisible');
  rect(collapsed, { height: 0 });
  root.appendChild(collapsed);

  expect(assertTargets(root)).toHaveLength(0);
  const measured = assertTargets(root, true);
  expect(measured).toHaveLength(1);
  expect(measured[0]).toContain('no height');
});

// A div control is invisible to a selector listing tag names, and two
// sliders nearly shipped unmeasured for exactly that reason. `data-tap` is
// the opt-in for a control built from anything else.
test('measures a control that is neither a button nor a link', () => {
  const root = document.createElement('div');
  const control = document.createElement('div');
  control.setAttribute('data-tap', '');
  control.className = 'custom-control';
  root.appendChild(control);

  // jsdom measures nothing, so `measured` is false and a zero-height control
  // is skipped rather than failed. What is being asserted here is that the
  // selector reaches it at all: with `measured` true a zero height is the
  // "absent, not small" failure, and that only happens if it was selected.
  expect(assertTargets(root, true).join(' ')).toContain('custom-control');
});

// The other way a control goes wrong while measuring a healthy 44px: a
// negative margin that assumes a padded parent it does not have puts it half
// under the bezel, where it reads as broken and taps badly.
test('a control sitting off the left edge is named, measured', () => {
  const root = document.createElement('div');
  rect(root, { height: 800, left: 0, width: 390 });
  const backBtn = el('button', { className: 'back-btn' }, '‹ Sessions');
  rect(backBtn, { height: 44, left: -8 });
  root.appendChild(backBtn);

  expect(assertTargets(root)).toHaveLength(0);
  const measured = assertTargets(root, true);
  expect(measured).toHaveLength(1);
  expect(measured[0]).toContain('left edge');
});

// An absolute path is one unbreakable token on a phone, and the whole of it
// was never the useful part: what tells a reader where they are is the end.
// Ellipsising in CSS alone would hide exactly the end, so the shortening has
// to happen in the text.
test('a working directory is named by the end of it, which is the part that says where you are', () => {
  expect(shortDir('/home/op/Programs/my_projects/tunel')).toBe('…/my_projects/tunel');
});

// Shortening a path that was already short would only add a character and
// take away the one thing an absolute path tells you for free.
test('a path with nothing to cut is shown whole', () => {
  expect(shortDir('/home/op')).toBe('/home/op');
  expect(shortDir('/home')).toBe('/home');
  expect(shortDir('/')).toBe('/');
});

// A trailing slash is the same directory, and must not read as an empty last
// component — the leaf is the whole point of keeping the end.
test('a trailing slash does not eat the name of the folder', () => {
  expect(shortDir('/home/op/Programs/tunel/')).toBe('…/Programs/tunel');
});

// Operator, verbatim: "the orphan 'you' looks ugly all alone." Each part of the
// grey line is one piece the engine may not break inside, so the line can only
// wrap between parts.
test('metaLine keeps the words exactly and makes each part one unbreakable piece', () => {
  const parts = ['Claude Code', 'Coordinator', 'Running', 'waiting for you'];
  const line = metaLine(parts);
  expect(line.tagName).toBe('DIV');
  expect(line.classList.contains('resident-meta')).toBe(true);
  expect(line.textContent).toBe(parts.join(' \u00b7 '));
  const spans = Array.from(line.querySelectorAll('.meta-part'));
  expect(spans.map((s) => s.textContent)).toEqual(['Claude Code \u00b7', 'Coordinator \u00b7', 'Running \u00b7', 'waiting for you']);
  expect(metaLine(['Claude Code']).textContent).toBe('Claude Code');
});

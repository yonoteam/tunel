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
  // Clock disagreement must not produce a negative relative age.
  expect(relativeTime(NOW + 5_000, NOW)).toBe('just now');
});

// Construct 09:05 from local wall-clock components so the expected output
// is independent of the test machine's time zone.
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
  // Filled and hollow dots distinguish state without relying on color.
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

// Tool summaries are tappable. Excluding them from measurement allowed
// a roughly 39px disclosure control to pass the target check.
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

// Supply geometry explicitly because jsdom has no layout.
function rect(el: Element, box: { height: number; left?: number; width?: number }): void {
  const left = box.left ?? 0;
  const width = box.width ?? 200;
  Object.defineProperty(el, 'getBoundingClientRect', {
    value: () => ({
      width, height: box.height, top: 0, left, right: left + width, bottom: box.height,
    }),
  });
}

// jsdom reports zero dimensions for every control. With `measured` false
// those zeros are skipped, but Chromium must report a zero-height control
// as missing rather than exempt it from the target check.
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

// Tag selectors miss custom controls such as slider divs. The `data-tap`
// attribute opts them into target measurement.
test('measures a control that is neither a button nor a link', () => {
  const root = document.createElement('div');
  const control = document.createElement('div');
  control.setAttribute('data-tap', '');
  control.className = 'custom-control';
  root.appendChild(control);

  // A zero-height failure with `measured` true proves that the selector
  // includes this custom control, even without jsdom layout.
  expect(assertTargets(root, true).join(' ')).toContain('custom-control');
});

// A 44px box can still be off screen. A negative margin that assumes
// parent padding can move the control beyond the left edge.
test('a control sitting off the left edge is named, measured', () => {
  const root = document.createElement('div');
  rect(root, { height: 800, left: 0, width: 390 });
  const backBtn = el('button', { className: 'back-btn' }, 'Sessions');
  rect(backBtn, { height: 44, left: -8 });
  root.appendChild(backBtn);

  expect(assertTargets(root)).toHaveLength(0);
  const measured = assertTargets(root, true);
  expect(measured).toHaveLength(1);
  expect(measured[0]).toContain('left edge');
});

// Keep the informative end of long absolute paths. CSS ellipsis alone
// would hide the last components instead.
test('a working directory is named by the end of it, which is the part that says where you are', () => {
  expect(shortDir('/home/op/Programs/my_projects/tunel')).toBe('…/my_projects/tunel');
});

// Shortening an already short path would add an ellipsis and lose
// its absolute-path indication.
test('a path with nothing to cut is shown whole', () => {
  expect(shortDir('/home/op')).toBe('/home/op');
  expect(shortDir('/home')).toBe('/home');
  expect(shortDir('/')).toBe('/');
});

// Ignore a trailing slash so it does not replace the final folder name
// with an empty component.
test('a trailing slash does not eat the name of the folder', () => {
  expect(shortDir('/home/op/Programs/tunel/')).toBe('…/Programs/tunel');
});

// A metadata phrase wrapped with its final word `you` alone on a line.
// Allow wrapping only between metadata parts so phrases such as
// waiting for you cannot leave you alone on a line.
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

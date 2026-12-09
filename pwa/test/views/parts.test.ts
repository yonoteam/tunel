// @vitest-environment jsdom
import { test, expect } from 'vitest';
import {
  relativeTime, clockTime, statePill, assertTargets, el, shortDir, metaLine,
  unfold, explanationText, pruneUnfolded, dismissible, recordBubble,
} from '../../src/views/parts.js';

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
  // 44px is the iOS guideline's minimum, a fact from outside this code: 43 fails and 44 passes.
  expect([43, 44].map((h) => { const r = el('div'); const b = r.appendChild(el('button')); rect(b, { height: h }); return assertTargets(r).length; })).toEqual([1, 0]);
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
// Waiting for you cannot leave you alone on a line.
test('metaLine keeps the words exactly and makes each part one unbreakable piece', () => {
  const parts = ['Claude Code', 'Coordinator', 'Running', 'Waiting for you'];
  const line = metaLine(parts);
  expect(line.tagName).toBe('DIV');
  expect(line.classList.contains('resident-meta')).toBe(true);
  expect(line.textContent).toBe(parts.join(' \u00b7 '));
  const spans = Array.from(line.querySelectorAll('.meta-part'));
  expect(spans.map((s) => s.textContent)).toEqual(['Claude Code \u00b7', 'Coordinator \u00b7', 'Running \u00b7', 'Waiting for you']);
  expect(metaLine(['Claude Code']).textContent).toBe('Claude Code');
});

/** Open or close a ▸ the way a tap does: the element's state changes and its
 *  `toggle` event follows. */
function setOpen(d: HTMLDetailsElement, open: boolean): void {
  d.open = open;
  d.dispatchEvent(new Event('toggle'));
}

// Mutation: append the triangle after the message in `unfold`. The child
// order assertion fails.
test('a ▸ starts closed, with the triangle left of the message and no word beside it', () => {
  const d = unfold({ key: 'k1', message: 'Records lost.', lead: 'L.', detail: 'd' });
  expect(d.tagName).toBe('DETAILS');
  expect(d.open).toBe(false);
  expect(d.classList.contains('unfold')).toBe(true);
  expect(d.getAttribute('data-unfold')).toBe('k1');
  const row = d.querySelector('summary > .unfold-row')!;
  const kids = Array.from(row.children);
  expect(kids.map((k) => `${k.tagName.toLowerCase()}.${k.getAttribute('class')}`)).toEqual(['svg.i tri', 'span.unfold-msg']);
  expect(d.querySelector('summary')!.textContent).toBe('Records lost.');
  expect(d.querySelector('button')).toBeNull();
});

// Mutation: join lead and detail with one newline. The text assertion fails.
test('opening it shows the lead, a blank line and the detail inside the same element', () => {
  const d = unfold({ key: 'k-text', message: 'Records lost.', lead: 'L.', detail: 'd' });
  const text = d.querySelector('.unfold-text')!;
  expect(text.parentElement).toBe(d);
  expect(text.hasAttribute('data-unfold-text')).toBe(true);
  expect(text.textContent).toBe('L.\n\nd');
  expect(explanationText(undefined, 'd')).toBe('d');
  expect(explanationText('L.', 'd')).toBe('L.\n\nd');
  const node = el('strong', {}, 'Bold message');
  const withNode = unfold({ key: 'k-node', message: node, detail: 'raw' });
  expect(withNode.querySelector('.unfold-msg > strong')).toBe(node);
  expect(withNode.querySelector('.unfold-text')!.textContent).toBe('raw');
});

// Mutation: drop the `unfolded.has(key)` restore in `unfold`. The rebuilt
// ▸ comes back closed.
test('a ▸ stays open across a redraw with new data while its message stays', () => {
  const first = unfold({ key: 'k2', message: 'One.', lead: 'L.', detail: 'old' });
  setOpen(first, true);
  const again = unfold({ key: 'k2', message: 'One.', lead: 'L.', detail: 'new' });
  expect(again.open).toBe(true);
  expect(again.querySelector('.unfold-text')!.textContent).toBe('L.\n\nnew');
  expect(unfold({ key: 'k3', message: 'Other.', detail: 'x' }).open).toBe(false);
});

// Mutation: ignore a toggle to closed (only ever add the key). The rebuilt
// ▸ comes back open.
test('closing it is kept too', () => {
  const d = unfold({ key: 'k4', message: 'Four.', detail: 'x' });
  setOpen(d, true);
  setOpen(d, false);
  expect(unfold({ key: 'k4', message: 'Four.', detail: 'x' }).open).toBe(false);
});

// Mutation: make `pruneUnfolded` a no-op. The ▸ built after its message
// went comes back open.
test('a ▸ whose message has gone comes back closed', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  const d = unfold({ key: 'k5', message: 'Five.', detail: 'x' });
  root.appendChild(d);
  setOpen(d, true);
  pruneUnfolded(root);
  expect(unfold({ key: 'k5', message: 'Five.', detail: 'x' }).open).toBe(true);
  d.remove();
  pruneUnfolded(root);
  expect(unfold({ key: 'k5', message: 'Five.', detail: 'x' }).open).toBe(false);
  root.remove();
});

// Keys are attribute values, so a key holding quotes or brackets must not
// break the lookup that keeps it.
// Mutation: prune by looking each key up in an attribute selector. The
// selector does not parse and the test fails.
test('a key with quotes and brackets is kept while its message stays', () => {
  const root = document.createElement('div');
  const key = 'refusal:1:stop:"x"]\\';
  const d = unfold({ key, message: 'Six.', detail: 'x' });
  root.appendChild(d);
  setOpen(d, true);
  pruneUnfolded(root);
  expect(unfold({ key, message: 'Six.', detail: 'x' }).open).toBe(true);
});

// A ▸ in a statusbanner goes inside `.s-main`, so the × that `dismissible`
// appends stays the banner's last child. Mutation: have `dismissible` insert
// the × before the banner's first child. The order assertion fails.
test('in a statusbanner the ▸ sits in s-main and the × stays last', () => {
  const banner = el('div', { className: 'statusbanner is-halt' });
  const main = el('div', { className: 's-main' });
  main.appendChild(unfold({ key: 'k-banner', message: 'Stop refused.', lead: 'L.', detail: 'd' }));
  banner.appendChild(main);
  expect(dismissible(banner, 'k-banner')).toBe(banner);
  const kids = Array.from(banner.children);
  expect(kids).toHaveLength(2);
  expect(kids[0]).toBe(main);
  expect(main.querySelector(':scope > details.unfold')).not.toBeNull();
  expect(kids[1]!.hasAttribute('data-dismiss')).toBe(true);
  expect(banner.lastElementChild!.hasAttribute('data-dismiss')).toBe(true);
});

// Mutation: give the bubble without `detail` a ▸ too (draw it through
// `unfold` with an empty detail). The flat bubble then has a summary and a
// triangle, and the first test fails.
test('a record bubble without details reads "<title>: <preview>" with no ▸ and no target', () => {
  const b = recordBubble({ key: 'rb-flat', title: 'Alpha', preview: 'Beta gamma.', time: '09:07' });
  expect(b.classList.contains('record-bubble')).toBe(true);
  expect(b.getAttribute('data-record')).toBe('rb-flat');
  expect(b.tagName).not.toBe('DETAILS');
  expect(b.querySelector('summary, .tri, button, [data-unfold-text]')).toBeNull();
  expect(b.querySelector('[data-record-title]')?.textContent).toBe('Alpha');
  expect(b.querySelector('[data-record-preview]')?.textContent).toBe('Beta gamma.');
  expect(b.querySelector('[data-record-time]')?.textContent).toBe('09:07');
  expect(b.textContent).toBe('Alpha: Beta gamma.09:07');
  expect(recordBubble({ key: 'rb-title', title: 'Alpha' }).textContent).toBe('Alpha');
});

// Mutation: hand `unfold` an empty detail in `recordBubble`. The opened
// text expectation fails.
test('a record bubble with details is one ▸ whose detail opens on the bubble itself', () => {
  const b = recordBubble({ key: 'rb-open', title: 'Alpha', preview: 'Beta.', detail: 'L.\n\nraw' }) as HTMLDetailsElement;
  expect(b.tagName).toBe('DETAILS');
  expect(b.classList.contains('record-bubble')).toBe(true);
  expect(b.getAttribute('data-record')).toBe('rb-open');
  expect(b.open).toBe(false);
  const row = b.querySelector('summary')!;
  expect(row.firstElementChild?.firstElementChild?.classList.contains('tri')).toBe(true);
  expect(row.textContent).toBe('Alpha: Beta.');
  const text = b.querySelector('[data-unfold-text]')!;
  // The opened text is a child of the bubble, so it lies on its background.
  expect(text.parentElement).toBe(b);
  expect(text.textContent).toBe('L.\n\nraw');
});

// Mutation: drop the `unfolded.has(key)` restore in `unfold`. The rebuilt
// bubble comes back closed.
test('an opened record bubble stays open when it is drawn again by its key', () => {
  const first = recordBubble({ key: 'rb-keep', title: 'Alpha', detail: 'old' }) as HTMLDetailsElement;
  first.open = true;
  first.dispatchEvent(new Event('toggle'));
  const again = recordBubble({ key: 'rb-keep', title: 'Alpha', detail: 'new' }) as HTMLDetailsElement;
  expect(again.open).toBe(true);
  expect((recordBubble({ key: 'rb-other', title: 'Alpha', detail: 'x' }) as HTMLDetailsElement).open).toBe(false);
});

// Mutation: drop the `cancelling` entry from LABELS.
test('every lifecycle and native state has an approved word, never the raw state', async () => {
  const { stateWord } = await import('../../src/views/parts.js');
  const { KNOWN_NATIVE_STATES, KNOWN_INDEPENDENT_STATES } = await import('../../src/model/lifecycle-facts.js');
  // `unknown` has no word on purpose: the status dot carries it.
  for (const state of [...KNOWN_NATIVE_STATES, ...KNOWN_INDEPENDENT_STATES].filter((s) => s !== 'unknown')) {
    const word = stateWord(state);
    expect(word, state).not.toBe(state);
    expect(word[0], state).toBe(word[0]!.toUpperCase());
  }
});

// Harness text behind a ▸ is its own node so the prose check can tell it
// from the lead. What the operator reads is unchanged: the same characters
// and line breaks as the one string the element held before.
// Mutation: put the blank line inside the quoted node. The quoted node's
// text no longer equals the detail.
test('a quoted detail is its own node and the text reads exactly as one string did', () => {
  const lead = 'L.';
  const detail = '{\n  "a": "b; c"\n}\n\nline two';
  const before = unfold({ key: 'k-q0', message: 'M.', lead, detail }).querySelector('.unfold-text')!;
  const after = unfold({ key: 'k-q1', message: 'M.', lead, detail, quoted: true }).querySelector('.unfold-text')!;
  expect(after.textContent).toBe(before.textContent);
  expect(after.textContent).toBe(explanationText(lead, detail));
  expect(after.querySelector('[data-quoted]')!.textContent).toBe(detail);
  expect(Array.from(after.childNodes).filter((n) => n.nodeType === Node.TEXT_NODE).map((n) => n.textContent).join(''))
    .toBe(`${lead}\n\n`);
  expect(before.querySelector('[data-quoted]')).toBeNull();
  const bare = unfold({ key: 'k-q2', message: 'M.', detail, quoted: true }).querySelector('.unfold-text')!;
  expect(bare.textContent).toBe(detail);
  expect(bare.querySelector('[data-quoted]')!.textContent).toBe(detail);
});

// Mutation: have `recordBubble` drop its lead. The text comparison fails.
test('a record bubble given its lead apart draws the same text as one given the joined string', () => {
  const lead = 'L.';
  const detail = 'raw;\nbytes';
  const joined = recordBubble({ key: 'r-q0', title: 'T', detail: explanationText(lead, detail) });
  const split = recordBubble({ key: 'r-q1', title: 'T', lead, detail, quoted: true });
  expect(split.querySelector('[data-unfold-text]')!.textContent).toBe(joined.querySelector('[data-unfold-text]')!.textContent);
  expect(split.querySelector('[data-unfold-text] [data-quoted]')!.textContent).toBe(detail);
  expect(split.textContent).toBe(joined.textContent);
  const plain = recordBubble({ key: 'r-q2', title: 'T', preview: 'p;', previewQuoted: true });
  expect(plain.querySelector('[data-record-preview]')!.hasAttribute('data-quoted')).toBe(true);
  expect(recordBubble({ key: 'r-q3', title: 'T', preview: 'p' }).querySelector('[data-quoted]')).toBeNull();
});

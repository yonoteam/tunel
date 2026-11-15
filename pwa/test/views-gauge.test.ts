// @vitest-environment jsdom
/**
 * The context gauge and its sheet.
 *
 * jsdom reports zero for every geometric measurement, so nothing here asserts
 * what anything *looks* like — the folder-against-ring ratio is arithmetic over
 * the declared numbers, and the real measurement belongs to the device layer.
 * What is tested here is what the drawing *says*: a dash is not a zero, the two
 * dash causes get two sentences, and `busy` is not a failure.
 */
import { test, expect, describe } from 'vitest';
import { contextGauge, folderBoxPx, noNumberReason, ringGlyph, ringOuterPx, FOLDER_STROKE } from '../src/views/gauge.js';
import { renderCompactSheet, compactStatusText } from '../src/views/compact-sheet.js';
import type { ModelRow } from '../src/views/types.js';

function row(over: Partial<ModelRow> = {}): ModelRow {
  return { id: 'm1', state: 'running', last_activity: 0, harness: 'claude-code', ...over };
}

const noop = () => {};
const handlers = { onCompact: noop, onCloseCompact: noop };

describe('the gauge', () => {
  test('a resident that has not reported draws a dash and never a zero', () => {
    // Nought is a confident claim about an almost-empty context. "I have not
    // been told" is a different fact and has to look different.
    const g = contextGauge('m1', row(), noop);
    expect(g.getAttribute('data-context-pct')).toBe('none');
    expect(g.querySelector('text')?.textContent).toBe('–');
    expect(g.querySelector('text')?.textContent).not.toBe('0');
  });

  test('a reading draws its own number', () => {
    const g = contextGauge('m1', row({ context_pct: 62 }), noop);
    expect(g.getAttribute('data-context-pct')).toBe('62');
    expect(g.querySelector('text')?.textContent).toBe('62');
  });

  test('the ring fills in proportion to the number', () => {
    const arcAt = (pct: number) => {
      const g = contextGauge('m1', row({ context_pct: pct }), noop);
      const arcs = [...g.querySelectorAll('circle')].filter((c) => c.getAttribute('stroke-dasharray'));
      return Number(arcs[arcs.length - 1]!.getAttribute('stroke-dasharray')!.split(' ')[0]);
    };
    expect(arcAt(62)).toBeGreaterThan(arcAt(31));
    expect(arcAt(31)).toBeGreaterThan(arcAt(8));
  });

  test('a session past its window still says the true number, with the ring full', () => {
    // The harness documents its own figure as "0-100+", and a session over its
    // limit is exactly when the operator most needs the real figure. Only the
    // drawing is clamped: a ring cannot show more than a full turn.
    const g = contextGauge('m1', row({ context_pct: 140 }), noop);
    expect(g.querySelector('text')?.textContent).toBe('140');
    const arcs = [...g.querySelectorAll('circle')].filter((c) => c.getAttribute('stroke-dasharray'));
    const [filled, empty] = arcs[arcs.length - 1]!.getAttribute('stroke-dasharray')!.split(' ').map(Number);
    expect(empty).toBeCloseTo(0, 1);
    expect(filled).toBeGreaterThan(0);
  });

  test('it is a real button, so the touch-target gate can see it', () => {
    // `assertTargets` selects native controls and `[role=button]`/`[data-tap]`
    // and silently measures nothing else. A div with a listener here would be
    // a control whose target nothing checks.
    expect(contextGauge('m1', row(), noop).tagName).toBe('BUTTON');
  });

  test('tapping it names the session it belongs to', () => {
    const tapped: string[] = [];
    const g = contextGauge('m1', row({ context_pct: 5 }), (id) => tapped.push(id));
    (g as HTMLButtonElement).click();
    expect(tapped).toEqual(['m1']);
  });

  test('the folder stands 95% as tall as the ring, and matches its stroke', () => {
    // The operator's own ask, and the reason it is arithmetic here rather than
    // a pixel written down: the ratio is what was asked for and the sizes are
    // an implementation of it.
    const { height } = folderBoxPx();
    const inkPx = (height * (13.5 + FOLDER_STROKE)) / 15.5;
    expect(inkPx / ringOuterPx()).toBeCloseTo(0.95, 2);
    // And the stroke: scaling a viewBox scales its stroke with it, so a folder
    // that matched on height alone drew visibly bolder and read as *larger*
    // than the ring rather than equal to it.
    const folderStrokePx = (height * FOLDER_STROKE) / 15.5;
    const ringStrokePx = (34 * 3) / 36;
    expect(folderStrokePx).toBeCloseTo(ringStrokePx, 1);
  });
});

test('the compact sheet says the files are untouched without naming the machine they are on', () => {
  const sheet = renderCompactSheet({ modelId: 'm1', row: row({ context_pct: 40 }) }, handlers);
  const said = Array.from(sheet.querySelectorAll('p')).map((p) => p.textContent ?? '');
  expect(said).toContain('Your files are untouched, and this transcript stays exactly as it is.');
  expect(said.join(' ')).not.toMatch(/server/i);
});

describe('the two reasons there is no number', () => {
  test('never reported, and reported without a window, are told apart', () => {
    expect(noNumberReason(row())).toBe('not-reported');
    expect(noNumberReason(row({ context_used: 40_000 }))).toBe('no-window');
    expect(noNumberReason(row({ context_pct: 3 }))).toBeNull();
  });

  test('each gets its own sentence, because explaining one with the other is wrong', () => {
    const stale = renderCompactSheet({ modelId: 'm1', row: row() }, handlers);
    const noWindow = renderCompactSheet({ modelId: 'm1', row: row({ context_used: 40_000 }) }, handlers);
    const text = (n: HTMLElement) => n.querySelector('[data-context-unknown-why]')!.textContent ?? '';
    expect(text(stale)).toBe('Unknown. Restart the session to see it.');
    // Telling somebody to restart a session would be useless advice here: the
    // harness reported perfectly well and simply cannot say how large its
    // window is, so restarting changes nothing.
    expect(text(noWindow)).not.toMatch(/restart/i);
    expect(text(noWindow)).toBe('No percentage — the harness didn’t say how large its context is.');
  });
});

describe('the sheet', () => {
  test('it says the files are untouched, which is the fear it exists to answer', () => {
    const sheet = renderCompactSheet({ modelId: 'm1', row: row({ context_pct: 62 }) }, handlers);
    expect(sheet.textContent).toContain('Your files are untouched');
    expect(sheet.textContent).toContain('transcript stays exactly as it is');
  });

  test('it names the tokens when it has both numbers', () => {
    const sheet = renderCompactSheet(
      { modelId: 'm1', row: row({ context_pct: 62, context_used: 124_000, context_window: 200_000 }) },
      handlers,
    );
    expect(sheet.textContent).toContain('124,000');
    expect(sheet.textContent).toContain('200,000');
  });

  test('the threshold line is drawn only where the harness reports one', () => {
    // Codex says how full it is and not what it does about it. A sheet that
    // invented a threshold would put a false sentence on the screen.
    const claude = renderCompactSheet(
      { modelId: 'm1', row: row({ context_pct: 4, context_threshold_pct: 97 }) }, handlers,
    );
    const codex = renderCompactSheet(
      { modelId: 'm1', row: row({ context_pct: 4, harness: 'codex' }) }, handlers,
    );
    expect(claude.querySelector('[data-context-threshold]')).not.toBeNull();
    expect(codex.querySelector('[data-context-threshold]')).toBeNull();
  });

  test('busy reads as a session that is working, never as a compaction that failed', () => {
    expect(compactStatusText({ state: 'acknowledged', result: 'busy' }))
      .toBe('Busy mid-turn — try again in a moment.');
    expect(compactStatusText({ state: 'acknowledged', result: 'busy' }))
      .not.toContain('failed');
  });

  test('a failure repeats the harness\'s own sentence rather than replacing it', () => {
    expect(compactStatusText({
      state: 'acknowledged', result: 'failed', detail: 'Not enough messages to compact.',
    })).toBe('Not enough messages to compact.');
  });

  test('an outcome word this build has never heard of still says something', () => {
    // A server newer than this app can answer with a word this build does not
    // know. A sheet that drew nothing for it would never close.
    expect(compactStatusText({ state: 'acknowledged', result: 'quantized' })).toContain('quantized');
  });

  test('Compact is held only while one is actually in flight', () => {
    const idle = renderCompactSheet({ modelId: 'm1', row: row({ context_pct: 5 }) }, handlers);
    const busy = renderCompactSheet(
      { modelId: 'm1', row: row({ context_pct: 5 }), status: { state: 'pending' } }, handlers,
    );
    expect((idle.querySelector('[data-compact-yes]') as HTMLButtonElement).disabled).toBe(false);
    expect((busy.querySelector('[data-compact-yes]') as HTMLButtonElement).disabled).toBe(true);
  });

  test('tapping Compact asks for the session the sheet is about', () => {
    const asked: string[] = [];
    const sheet = renderCompactSheet(
      { modelId: 'm1', row: row({ context_pct: 5 }) },
      { onCompact: (id) => asked.push(id), onCloseCompact: noop },
    );
    (sheet.querySelector('[data-compact-yes]') as HTMLButtonElement).click();
    expect(asked).toEqual(['m1']);
  });
});

// The operator's (a): a red outcome on this sheet carries the 44px ×, keyed by
// the compact it belongs to; a grey busy and a green compacted carry none.
describe('putting a red compact outcome away', () => {
  const sheet = (status: Parameters<typeof compactStatusText>[0], modelId = 'mx1') =>
    renderCompactSheet({ modelId, row: row(), status }, handlers);

  test('a red line has a ×, a grey or green one has none', () => {
    const x = (s: Parameters<typeof compactStatusText>[0]) =>
      sheet(s).querySelector('[data-compact-status] [data-dismiss]');
    expect(x({ state: 'unacknowledged', nonce: 'a' })).not.toBeNull();
    expect(x({ state: 'acknowledged', result: 'failed', nonce: 'b' })).not.toBeNull();
    expect(x({ state: 'acknowledged', result: 'busy', nonce: 'c' })).toBeNull();
    expect(x({ state: 'acknowledged', result: 'compacted', nonce: 'd' })).toBeNull();
    expect(x({ state: 'pending', nonce: 'e' })).toBeNull();
  });

  test('a dismissed line stays away for that compact, and the next tap shows again', () => {
    const status = { state: 'unacknowledged' as const, nonce: 'n1' };
    const first = sheet(status, 'mx2');
    (first.querySelector('[data-dismiss]') as HTMLElement).click();
    expect(first.querySelector('[data-compact-status]')).toBeNull();
    expect(sheet(status, 'mx2').querySelector('[data-compact-status]')).toBeNull();
    expect(sheet({ ...status, nonce: 'n2' }, 'mx2').querySelector('[data-compact-status]')).not.toBeNull();
    expect(sheet(status, 'mx3').querySelector('[data-compact-status]')).not.toBeNull();
  });
});

// The ring is shared with Settings' Weekly limits ("With a similar circle that
// we use for compaction?" — the operator). Pinned as the exact markup the
// gauge drew before the drawing was lifted out, so lifting it changed nothing
// anybody can see.
describe('the ring, drawn on its own', () => {
  const BEFORE = {
    62: '<svg width="34" height="34" viewBox="0 0 36 36" aria-hidden="true"><circle cx="18" cy="18" r="15" fill="none" stroke="var(--line-2)" stroke-width="3"></circle><circle cx="18" cy="18" r="15" fill="none" stroke="var(--accent)" stroke-width="3" stroke-dasharray="58.4 35.8" stroke-linecap="round" transform="rotate(-90 18 18)"></circle><text x="18" y="18" text-anchor="middle" dominant-baseline="central" font-size="11.5" font-weight="700" fill="var(--ink)">62</text></svg>',
    none: '<svg width="34" height="34" viewBox="0 0 36 36" aria-hidden="true"><circle cx="18" cy="18" r="15" fill="none" stroke="var(--line-2)" stroke-width="3" stroke-dasharray="3 4"></circle><text x="18" y="18" text-anchor="middle" dominant-baseline="central" font-size="11.5" font-weight="700" fill="var(--muted)">–</text></svg>',
    140: '<svg width="34" height="34" viewBox="0 0 36 36" aria-hidden="true"><circle cx="18" cy="18" r="15" fill="none" stroke="var(--line-2)" stroke-width="3"></circle><circle cx="18" cy="18" r="15" fill="none" stroke="var(--accent)" stroke-width="3" stroke-dasharray="94.2 0.0" stroke-linecap="round" transform="rotate(-90 18 18)"></circle><text x="18" y="18" text-anchor="middle" dominant-baseline="central" font-size="11.5" font-weight="700" fill="var(--ink)">140</text></svg>',
  } as const;

  test('ringGlyph draws exactly what the gauge drew', () => {
    expect(ringGlyph(62).outerHTML).toBe(BEFORE[62]);
    expect(ringGlyph(undefined).outerHTML).toBe(BEFORE.none);
    expect(ringGlyph(140).outerHTML).toBe(BEFORE[140]);
  });

  test('the gauge still draws that same ring', () => {
    expect(contextGauge('m1', row({ context_pct: 62 }), noop).querySelector('svg')!.outerHTML).toBe(BEFORE[62]);
    expect(contextGauge('m1', row(), noop).querySelector('svg')!.outerHTML).toBe(BEFORE.none);
    expect(contextGauge('m1', row({ context_pct: 140 }), noop).querySelector('svg')!.outerHTML).toBe(BEFORE[140]);
  });
});

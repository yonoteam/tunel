// @vitest-environment jsdom
/** jsdom reports zero geometry, so test content and declared-size arithmetic
 * here. The device layer measures rendered geometry. */
import { compactSheetLine, COMPACT_SHEET_SENTENCE } from '../src/model/server-words.js';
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
    // Zero claims a nearly empty context. Missing readings establish no usage.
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
    // The harness reports 0–100+ percent. Preserve over-limit readings and
    // clamp only the ring, which cannot exceed one full turn.
    const g = contextGauge('m1', row({ context_pct: 140 }), noop);
    expect(g.querySelector('text')?.textContent).toBe('140');
    const arcs = [...g.querySelectorAll('circle')].filter((c) => c.getAttribute('stroke-dasharray'));
    const [filled, empty] = arcs[arcs.length - 1]!.getAttribute('stroke-dasharray')!.split(' ').map(Number);
    expect(empty).toBeCloseTo(0, 1);
    expect(filled).toBeGreaterThan(0);
  });

  test('it is a real button, so the touch-target gate can see it', () => {
    // The target gate selects native controls, `[role=button]` and
    // `[data-tap]`. A div with only a listener would escape measurement.
    expect(contextGauge('m1', row(), noop).tagName).toBe('BUTTON');
  });

  test('tapping it names the session it belongs to', () => {
    const tapped: string[] = [];
    const g = contextGauge('m1', row({ context_pct: 5 }), (id) => tapped.push(id));
    (g as HTMLButtonElement).click();
    expect(tapped).toEqual(['m1']);
  });

  test('the folder stands 95% as tall as the ring, and matches its stroke', () => {
    // Assert the requested ratio rather than hardcoded pixel sizes so
    // independent changes to either glyph cannot alter their relative scale.
    const { height } = folderBoxPx();
    const inkPx = (height * (13.5 + FOLDER_STROKE)) / 15.5;
    expect(inkPx / ringOuterPx()).toBeCloseTo(0.95, 2);
    // ViewBox scaling also scales stroke. Matching height alone made the
    // folder look bolder and larger than the ring.
    const folderStrokePx = (height * FOLDER_STROKE) / 15.5;
    const ringStrokePx = (34 * 3) / 36;
    expect(folderStrokePx).toBeCloseTo(ringStrokePx, 1);
  });
});

test('the compact sheet names no machine, in its lines or behind its ?', () => {
  const sheet = renderCompactSheet({ modelId: 'm1', row: row({ context_pct: 40 }) }, handlers);
  expect(sheet.textContent).not.toMatch(/server/i);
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
    expect(text(stale)).toMatch(/restart/i);
    // A reported reading without a window size cannot become a percentage
    // by restarting. Do not offer restart as the remedy for this case.
    expect(text(noWindow)).not.toMatch(/restart/i);
    expect(text(noWindow)).not.toBe(text(stale));
  });
});

describe('the sheet', () => {
  test('what compacting does is behind the ? beside the heading, closed until tapped', () => {
    const sheet = renderCompactSheet({ modelId: 'm1', row: row({ context_pct: 62 }) }, handlers);
    const q = sheet.querySelector('button[data-help="Context"]') as HTMLButtonElement;
    const text = sheet.querySelector('[data-help-text="Context"]') as HTMLElement;
    expect(q.parentElement!.querySelector('h3')).not.toBeNull();
    expect(q.parentElement!.lastElementChild).toBe(q);
    expect(text.hidden).toBe(true);
    const outside = Array.from(sheet.querySelectorAll('p')).filter((p) => !text.contains(p));
    expect(outside.map((p) => p.textContent).join(' ')).not.toContain(text.textContent!.slice(0, 20));
    q.click();
    expect(text.hidden).toBe(false);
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
    // A Codex usage reading does not report an automatic compaction threshold.
    // Do not invent one in the sheet.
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
      .toBe(compactSheetLine('busy', '').line);
    expect(compactStatusText({ state: 'acknowledged', result: 'busy' }))
      .not.toContain('failed');
  });

  test('a failure draws the line the server-words function gives for its detail', () => {
    for (const detail of ['Not enough messages to compact.', 'Session not connected. Try again.']) {
      expect(compactStatusText({ state: 'acknowledged', result: 'failed', detail }))
        .toBe(compactSheetLine('failed', detail).line);
    }
    expect(compactSheetLine('failed', 'Session not connected. Try again.').line)
      .not.toBe('Session not connected. Try again.');
  });

  test('an outcome word this build has never heard of still says something', () => {
    // New server outcomes still need display text. A blank would leave no
    // explanation of the completed request.
    expect(compactStatusText({ state: 'acknowledged', result: 'quantized' }))
      .toBe(compactSheetLine('quantized', '').line);
  });

  test('Compact is held only while one is actually in flight', () => {
    const idle = renderCompactSheet({ modelId: 'm1', row: row({ context_pct: 5 }) }, handlers);
    const busy = renderCompactSheet(
      { modelId: 'm1', row: row({ context_pct: 5 }), status: { state: 'pending' } }, handlers,
    );
    expect((idle.querySelector('[data-compact-yes]') as HTMLButtonElement).disabled).toBe(false);
    expect((busy.querySelector('[data-compact-yes]') as HTMLButtonElement).disabled).toBe(true);
  });

  // Mutation: draw the pending status line again, or keep the label Compact.
  test('while compacting, the button itself reads Compacting… and nothing else is drawn', () => {
    const sheet = renderCompactSheet(
      { modelId: 'm1', row: row({ context_pct: 5 }), status: { state: 'pending', nonce: 'n1' } }, handlers,
    );
    const yes = sheet.querySelector('[data-compact-yes]') as HTMLButtonElement;
    expect(yes.disabled).toBe(true);
    expect(yes.textContent).toBe(COMPACT_SHEET_SENTENCE.compacting);
    expect(yes.classList.contains('btn--accent'), 'the green it has today').toBe(true);
    expect(sheet.querySelector('[data-compact-status]')).toBeNull();
  });

  // Mutation: ignore the row's state in `isCompacting`.
  test('a resident that is not running is not compacting, whatever was asked', () => {
    const sheet = renderCompactSheet(
      { modelId: 'm1', row: row({ state: 'stopped' }), status: { state: 'pending', nonce: 'n1' } }, handlers,
    );
    const yes = sheet.querySelector('[data-compact-yes]') as HTMLButtonElement;
    expect(yes.disabled).toBe(false);
    expect(yes.textContent).toBe('Compact');
    expect(sheet.querySelector('[data-compact-status]')).toBeNull();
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

// Red compact outcomes have a 44px dismissal keyed by request.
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

// Weekly limits must use a ring like the compaction gauge.
// Settings weekly limits share this ring. Compare literal markup to keep
// extracting or reusing the glyph from changing its rendered form.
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

// @vitest-environment jsdom
import { expect, test, vi } from 'vitest';
import { HistoryDriver } from '../../src/model/history-driver.js';
import { HistoryDiagnostics, installHistoryDiagnostics } from '../../src/diagnostics/history.js';
import { renderHistoryWindow } from '../../src/views/history-window.js';
import type { DiagEvent } from '../../src/diagnostics/schema.js';

const older = { kind: 'approach', direction: 'older', rearm: true } as const;

test('the_driver_notes_asked_cancelled_edge_and_failed', () => {
  const effects: string[] = [];
  const observed: string[] = [];
  const deps = {
    read: (direction: string) => effects.push(direction),
    cancelRead: () => { effects.push('cancel'); },
    changed: () => {},
    later: () => () => {},
  };
  const clean = new HistoryDriver(deps);
  clean.dispatch(older);
  clean.dispatch({ kind: 'failed' });
  clean.dispatch({ kind: 'cancel' });
  clean.dispatch(older);
  clean.committed(true, true, 'floor');
  const expectedEffects = effects.splice(0);

  const observedDriver = new HistoryDriver({ ...deps, observe: (note) => observed.push(note.phase) });
  observedDriver.dispatch(older);
  observedDriver.dispatch({ kind: 'failed' });
  observedDriver.dispatch({ kind: 'cancel' });
  observedDriver.dispatch(older);
  observedDriver.committed(true, true, 'floor');
  expect(observedDriver.state).toEqual(clean.state);
  expect(effects).toEqual(expectedEffects);
  expect(observed).toEqual(['asked', 'failed', 'cancelled', 'asked', 'edge']);
});

test('a_throwing_observe_still_sends_the_read', () => {
  const read = vi.fn();
  const driver = new HistoryDriver({
    read, cancelRead() {}, changed() {}, later: () => () => {},
    observe() { throw new Error('test observer failure'); },
  });
  expect(() => driver.dispatch(older)).not.toThrow();
  expect(read).toHaveBeenCalledWith('older');
});

test('a_cancelled_then_retried_demand_gets_a_new_batch_and_a_reopened_pane_gets_a_new_number', () => {
  const notes: DiagEvent[] = [];
  let tail = document.createElement('div');
  let nextPane = 0;
  let time = 0;
  const panes = new WeakMap<HTMLElement, number>();
  const detach = installHistoryDiagnostics(document, (event) => notes.push(event), (node) => {
    if (!panes.has(node)) panes.set(node, ++nextPane);
    return panes.get(node)!;
  }, () => time);
  try {
    const history = new HistoryDiagnostics(() => tail, 'trace/test');
    const note = { direction: 'older', floor: false, newest: true } as const;
    history.note({ ...note, phase: 'asked' });
    const first = history.reading()!;
    first('read-sent');
    history.note({ ...note, phase: 'cancelled' });
    history.note({ ...note, phase: 'asked' });
    const second = history.reading()!;
    second('read-sent');
    time = 12;
    first('read-answered');
    second('read-answered');
    history.committed({ floor: true, newest: false, seq: 10 });
    history.painting(300)!({ added: 100, removed: 99, correction: 33, anchorIndex: 0 });
    tail = document.createElement('div');
    history.note({ ...note, phase: 'asked' });
    expect(notes).toMatchObject([
      { pane_no: 1, batch: 1, phase: 'asked' },
      { pane_no: 1, batch: 1, phase: 'read-sent' },
      { pane_no: 1, batch: 1, phase: 'cancelled' },
      { pane_no: 1, batch: 2, phase: 'asked' },
      { pane_no: 1, batch: 2, phase: 'read-sent' },
      { pane_no: 1, batch: 1, phase: 'read-answered' },
      { pane_no: 1, batch: 2, phase: 'read-answered' },
      { pane_no: 1, batch: 2, phase: 'committed', seq: 10, part: 0, since_ask_ms: 12, correction: 33, rows_added: 100, rows_removed: 99 },
      { pane_no: 2, batch: 3, phase: 'asked' },
    ]);
  } finally { detach(); }
});

test.each([{ limit: 75, residual: 25 }, { limit: 200, residual: 0 }])(
  'history paint reports a residual of $residual after the requested correction',
  ({ limit, residual }) => {
    const notes: DiagEvent[] = [];
    const tail = document.createElement('div');
    let top = 60;
    Object.defineProperties(tail, {
      scrollTop: { get: () => top, set: (wanted: number) => { top = Math.min(limit, wanted); } },
      clientHeight: { value: 100 },
      scrollHeight: { value: 300 },
    });
    tail.getBoundingClientRect = () => ({ top: 0 } as DOMRect);
    const a = { key: 'a', record: 'a', sources: ['a'] };
    const b = { key: 'b', record: 'b', sources: ['b'] };
    const box = document.createElement('div');
    box.setAttribute('data-history-row', 'a');
    box.getBoundingClientRect = () => {
      const y = 70 + (tail.firstElementChild?.nextElementSibling !== box ? 40 : 0) - top;
      return { top: y, bottom: y + 20 } as DOMRect;
    };
    tail.append(box);
    const detach = installHistoryDiagnostics(document, (event) => notes.push(event), () => 1, () => 0);
    try {
      const history = new HistoryDiagnostics(() => tail, 'trace/test');
      const after = renderHistoryWindow(tail, [b, a], () => document.createElement('div'), { hasEarlier: false },
        new Map([['a', a]]), undefined, undefined, history.painting(2));
      expect(notes).toMatchObject([{ kind: 'render', rows: 2, correction: residual }]);
      history.note({ phase: 'asked', direction: 'older', floor: false, newest: true });
      history.committed({ floor: true, newest: false, seq: 1 });
      renderHistoryWindow(tail, [b, a], () => document.createElement('div'), { hasEarlier: false },
        after, undefined, undefined, history.painting(2));
      expect(notes.at(-1)).toMatchObject({ kind: 'history', phase: 'committed', correction: 0, part: 1 });
    } finally { detach(); }
  },
);

test('a paint without a comparable anchor is distinct from a measured zero', () => {
  const events: DiagEvent[] = [];
  const pane = document.createElement('div');
  const detach = installHistoryDiagnostics(document, (event) => events.push(event), () => 1, () => 0);
  try {
    const history = new HistoryDiagnostics(() => pane, 'trace/test');
    history.painting(0)!({ added: 0, removed: 0 });
    expect(events.at(-1)).not.toHaveProperty('correction');
    history.note({ phase: 'asked', direction: 'older', floor: false, newest: true });
    history.committed({ floor: true, newest: false, seq: 1 });
    history.painting(0)!({ added: 0, removed: 0 });
    expect(events.at(-1)).toMatchObject({ kind: 'history', phase: 'committed', correction: 0, seq: 1 });
    expect(events.at(-1)).not.toHaveProperty('part');
  } finally { detach(); }
});

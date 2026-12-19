// @vitest-environment jsdom
import { afterEach, beforeEach, expect, test, vi } from 'vitest';
import { attachInteractions, MIC_PREPARING_MS, startMicDiagnostics } from '../../src/diagnostics/sources.js';
import type { DiagEvent, MicEvent } from '../../src/diagnostics/schema.js';

function recording(record?: (event: DiagEvent) => void) {
  const events: DiagEvent[] = [];
  const root = document.createElement('main');
  const field = document.createElement('textarea');
  field.setAttribute('data-chat', '');
  root.append(field);
  document.body.append(root);
  const attached = attachInteractions(root, window, record ?? ((event) => events.push(event)), [], [],
    { screen: 'conversation' });
  return {
    root, field,
    mic: () => events.filter((event): event is MicEvent => event.kind === 'mic'),
    close() { attached.close(); root.remove(); },
  };
}

function activation(state: { isActive: boolean; hasBeenActive: boolean } | undefined) {
  Object.defineProperty(window.navigator, 'userActivation', { value: state, configurable: true });
}

beforeEach(() => { vi.useFakeTimers(); });
afterEach(() => {
  vi.useRealTimers();
  Reflect.deleteProperty(window.navigator, 'userActivation');
  document.body.replaceChildren();
});

// Mutation: number attempts across recordings, or drop the activation flags.
test('a tap opens an attempt numbered within its recording, with focus and activation', () => {
  const r = recording();
  try {
    r.field.focus();
    activation({ isActive: false, hasBeenActive: true });
    startMicDiagnostics(document, 'composer', r.field);
    activation(undefined);
    vi.advanceTimersByTime(30);
    startMicDiagnostics(document, 'editor', r.root.appendChild(document.createElement('div')));
    expect(r.mic()).toEqual([
      { kind: 'mic', t: 0, attempt: 1, stage: 'tap', since_tap_ms: 0, target: 'composer', focused: true,
        activation_now: false, activation_ever: true },
      { kind: 'mic', t: 0, attempt: 2, stage: 'tap', since_tap_ms: 0, target: 'editor', focused: false },
    ]);
  } finally { r.close(); }
  const next = recording();
  try {
    startMicDiagnostics(document, 'composer', next.field);
    expect(next.mic().map((event) => event.attempt)).toEqual([1]);
  } finally { next.close(); }
});

// Mutation: keep the hook installed after the recording closes.
test('with no recording a tap notes nothing and leaves no timer', () => {
  const field = document.createElement('textarea');
  document.body.append(field);
  expect(startMicDiagnostics(document, 'composer', field)).toBeUndefined();
  expect(vi.getTimerCount()).toBe(0);
  const r = recording();
  r.close();
  expect(startMicDiagnostics(document, 'composer', field)).toBeUndefined();
  expect(vi.getTimerCount()).toBe(0);
});

// Mutation: copy the error's name or message, or pass an unknown state through.
test('steps are closed words: an error is a fixed name, a state outside the list is other', () => {
  const r = recording();
  try {
    const note = startMicDiagnostics(document, 'composer', r.field)!;
    vi.advanceTimersByTime(12);
    note({ stage: 'resume', outcome: 'ok', contextBefore: 'suspended', context: 'running' });
    note({ stage: 'media', outcome: 'failed', error: new DOMException('The request is not allowed', 'NotAllowedError') });
    note({ stage: 'track', outcome: 'failed', track: { readyState: 'live', muted: true } });
    note({ stage: 'worklet-load', outcome: 'failed', error: new Error('/home/someone/private path') });
    note({ stage: 'worklet-ready', outcome: 'timeout', context: 'a new state', track: null });
    note({ stage: 'context', outcome: 'failed', error: new DOMException('x', 'OverconstrainedError') });
    note({ stage: 'begin', outcome: 'failed', error: { name: 'SecurityError' } });
    note({ stage: 'cancelled', cause: 'tap' });
    expect(r.mic().slice(1)).toEqual([
      { kind: 'mic', t: 0, attempt: 1, stage: 'resume', since_tap_ms: 12, outcome: 'ok',
        context_before: 'suspended', context: 'running' },
      { kind: 'mic', t: 0, attempt: 1, stage: 'media', since_tap_ms: 12, outcome: 'failed', error: 'not-allowed' },
      { kind: 'mic', t: 0, attempt: 1, stage: 'track', since_tap_ms: 12, outcome: 'failed', track: 'live-muted' },
      { kind: 'mic', t: 0, attempt: 1, stage: 'worklet-load', since_tap_ms: 12, outcome: 'failed', error: 'other' },
      { kind: 'mic', t: 0, attempt: 1, stage: 'worklet-ready', since_tap_ms: 12, outcome: 'timeout',
        context: 'other', track: 'absent' },
      { kind: 'mic', t: 0, attempt: 1, stage: 'context', since_tap_ms: 12, outcome: 'failed', error: 'overconstrained' },
      { kind: 'mic', t: 0, attempt: 1, stage: 'begin', since_tap_ms: 12, outcome: 'failed', error: 'security' },
      { kind: 'mic', t: 0, attempt: 1, stage: 'cancelled', since_tap_ms: 12, cause: 'tap' },
    ]);
    expect(JSON.stringify(r.mic())).not.toMatch(/request is not allowed|someone|private|Error/);
  } finally { r.close(); }
});

// Mutation: drop the error guard so a timeout or a success carries one.
test('an error is kept only on a failure, and the first buffer is noted once', () => {
  const r = recording();
  try {
    const note = startMicDiagnostics(document, 'composer', r.field)!;
    note({ stage: 'media', outcome: 'timeout', error: new DOMException('x', 'AbortError') });
    note({ stage: 'first-buffer' });
    note({ stage: 'first-buffer' });
    expect(r.mic().slice(1).map(({ stage, outcome, error }) => ({ stage, outcome, error }))).toEqual([
      { stage: 'media', outcome: 'timeout', error: undefined },
      { stage: 'first-buffer', outcome: undefined, error: undefined },
    ]);
  } finally { r.close(); }
});

// Mutation: observe at a different time, more than once, or after the first buffer.
test('an attempt still preparing is observed once, five seconds after its tap', () => {
  const r = recording();
  try {
    startMicDiagnostics(document, 'composer', r.field);
    vi.advanceTimersByTime(MIC_PREPARING_MS - 1);
    expect(r.mic().map((event) => event.stage)).toEqual(['tap']);
    vi.advanceTimersByTime(1);
    vi.advanceTimersByTime(MIC_PREPARING_MS * 3);
    expect(r.mic().slice(1)).toEqual([
      { kind: 'mic', t: 0, attempt: 1, stage: 'preparing', since_tap_ms: MIC_PREPARING_MS },
    ]);
    expect(MIC_PREPARING_MS).toBe(5_000);
  } finally { r.close(); }
});

test.each([
  ['the first buffer', { stage: 'first-buffer' }],
  ['a failed step', { stage: 'media', outcome: 'failed' }],
  ['a timed-out step', { stage: 'resume', outcome: 'timeout' }],
  ['the start request', { stage: 'begin', outcome: 'ok' }],
  ['a cancel', { stage: 'cancelled', cause: 'navigation' }],
] as const)('%s ends the five-second observation', (_name, ending) => {
  const r = recording();
  try {
    const note = startMicDiagnostics(document, 'composer', r.field)!;
    note({ stage: 'resume', outcome: 'ok', context: 'running' });
    note(ending);
    expect(vi.getTimerCount()).toBe(0);
    vi.advanceTimersByTime(MIC_PREPARING_MS);
    expect(r.mic().some((event) => event.stage === 'preparing')).toBe(false);
  } finally { r.close(); }
});

// Mutation: leave the observation timer when the recording stops.
test('stopping the recording ends every observation and later notes are dropped', () => {
  const r = recording();
  const note = startMicDiagnostics(document, 'composer', r.field)!;
  r.close();
  expect(vi.getTimerCount()).toBe(0);
  const next = recording();
  try {
    note({ stage: 'media', outcome: 'ok' });
    vi.advanceTimersByTime(MIC_PREPARING_MS);
    expect(next.mic()).toEqual([]);
  } finally { next.close(); }
});

// Mutation: let a throwing recorder escape the note.
test('a throwing recorder never reaches the microphone', () => {
  const r = recording(() => { throw new Error('test recorder failure'); });
  try {
    const note = startMicDiagnostics(document, 'composer', r.field);
    expect(note).toBeDefined();
    expect(() => note!({ stage: 'media', outcome: 'ok' })).not.toThrow();
    expect(() => vi.advanceTimersByTime(MIC_PREPARING_MS)).not.toThrow();
  } finally { r.close(); }
});

test('an attempt notes a bounded number of steps', () => {
  const r = recording();
  try {
    const note = startMicDiagnostics(document, 'composer', r.field)!;
    for (let i = 0; i < 100; i += 1) note({ stage: 'resume', outcome: 'ok' });
    expect(r.mic().length).toBeLessThanOrEqual(24);
  } finally { r.close(); }
});

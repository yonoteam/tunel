// @vitest-environment jsdom
import { afterEach, beforeEach, expect, test, vi } from 'vitest';
import { DictationController, type DictationTarget } from '../src/dictation.js';
import type { CaptureInterruption, CaptureSession } from '../src/audio-capture.js';
import { attachInteractions, MIC_PREPARING_MS, type MicObserver } from '../src/diagnostics/sources.js';
import type { DiagEvent, MicEvent } from '../src/diagnostics/schema.js';

type ComposerTarget = Extract<DictationTarget, { kind: 'composer' }>;

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((yes) => { resolve = yes; });
  return { promise, resolve };
}

function target(root: HTMLElement): ComposerTarget {
  const shell = document.createElement('section');
  shell.setAttribute('data-session', 'resident-a');
  const input = document.createElement('textarea');
  input.setAttribute('data-chat', '');
  input.value = 'hello';
  const button = document.createElement('button');
  button.setAttribute('data-dictate', '');
  const status = document.createElement('div');
  shell.append(input, button, status);
  root.append(shell);
  return { kind: 'composer', shell, input, button, status };
}

function pointerDown(): PointerEvent {
  const event = new Event('pointerdown', { bubbles: true, cancelable: true }) as PointerEvent;
  Object.defineProperties(event, { pointerId: { value: 7 }, isPrimary: { value: true }, button: { value: 0 } });
  return event;
}

class FakeTransport {
  begins = 0;
  appended = 0;
  failBegin = false;
  failAppend = false;
  begin(): string {
    if (this.failBegin) throw new Error('Request with /home/someone/secret in it');
    this.begins += 1;
    return 'nonce';
  }
  acceptReady(): void {}
  append(): void {
    if (this.failAppend) throw new Error('link closed');
    this.appended += 1;
  }
  finish = vi.fn(async () => {});
  cancel = vi.fn(async () => {});
  settle = vi.fn();
}

/** One dictation attempt with its capture held open, recorded or not. */
function attempt(options: { recording: boolean; record?: (event: DiagEvent) => void }) {
  const root = document.createElement('main');
  document.body.append(root);
  const t = target(root);
  const events: DiagEvent[] = [];
  const attached = options.recording
    ? attachInteractions(root, window, options.record ?? ((event) => events.push(event)), [], [], { screen: 'conversation' })
    : undefined;
  const ready = deferred<CaptureSession>();
  const interrupted = deferred<CaptureInterruption>();
  let pcm!: (bytes: Uint8Array) => void;
  let observer: MicObserver | undefined;
  const capture = vi.fn((onChunk: (bytes: Uint8Array) => void, observe?: MicObserver) => {
    pcm = onChunk;
    observer = observe;
    return ready.promise;
  });
  const transport = new FakeTransport();
  const controller = new DictationController({
    conn: { sendDictateBegin: vi.fn(() => 'nonce'), retireDictation: vi.fn() },
    capture, createTransport: () => transport, requestId: () => 'request-1',
  });
  const session = { interrupted: interrupted.promise, stop: vi.fn(async () => {}), cancel: vi.fn(async () => {}) };
  return {
    t, controller, capture, transport, session,
    observer: () => observer,
    tap: () => controller.tap('resident-a', t, pointerDown()),
    async open() { ready.resolve(session); await Promise.resolve(); await Promise.resolve(); },
    async sound() { pcm(new Uint8Array([1, 2])); await Promise.resolve(); },
    interrupt: (reason: CaptureInterruption) => interrupted.resolve(reason),
    mic: () => events.filter((event): event is MicEvent => event.kind === 'mic')
      .map(({ stage, outcome, error, cause, target: kind, focused }) => ({
        stage, ...(outcome ? { outcome } : {}), ...(error ? { error } : {}), ...(cause ? { cause } : {}),
        ...(kind ? { target: kind, focused } : {}),
      })),
    close() { attached?.close(); root.remove(); },
  };
}

const flush = async () => { for (let i = 0; i < 6; i += 1) await Promise.resolve(); };

beforeEach(() => { vi.useFakeTimers(); });
afterEach(() => { vi.useRealTimers(); document.body.replaceChildren(); });

// Mutation: note the tap after starting the capture, or skip the first buffer or the start request.
test('a recorded attempt notes its tap, first buffer and start request, and records exactly as an unrecorded one', async () => {
  const results = [];
  for (const recording of [false, true]) {
    const a = attempt({ recording });
    try {
      a.t.input.focus();
      a.tap();
      expect(a.capture).toHaveBeenCalledTimes(1);
      expect(document.activeElement).toBe(a.t.input);
      await a.open();
      await a.sound();
      await a.sound();
      results.push({
        state: a.controller.state, begins: a.transport.begins, appended: a.transport.appended,
        recording: a.t.button.hasAttribute('data-recording'), status: a.t.status.textContent,
        focused: document.activeElement === a.t.input,
      });
      if (recording) {
        expect(a.observer()).toBeTypeOf('function');
        expect(a.mic()).toEqual([
          { stage: 'tap', target: 'composer', focused: true },
          { stage: 'first-buffer' },
          { stage: 'begin', outcome: 'ok' },
        ]);
      } else {
        expect(a.observer()).toBeUndefined();
      }
    } finally { a.close(); }
  }
  expect(results[1]).toEqual(results[0]);
  expect(results[0]).toMatchObject({ state: 'recording', begins: 1, appended: 2, recording: true });
});

// Mutation: start the five-second observation without a recording.
test('without a recording a tap starts no timer; with one, only the observation, which stops nothing', async () => {
  const off = attempt({ recording: false });
  try {
    off.tap();
    expect(vi.getTimerCount()).toBe(0);
  } finally { off.close(); }
  const on = attempt({ recording: true });
  try {
    on.tap();
    expect(vi.getTimerCount()).toBe(1);
    vi.advanceTimersByTime(MIC_PREPARING_MS);
    expect(on.controller.state).toBe('acquiring-permission');
    expect(on.t.button.hasAttribute('data-dictation-busy')).toBe(true);
    expect(on.mic().map((event) => event.stage)).toEqual(['tap', 'preparing']);
    await on.open();
    await on.sound();
    expect(on.controller.state).toBe('recording');
  } finally { on.close(); }
});

test.each([
  ['a second tap while preparing', 'tap', (a: ReturnType<typeof attempt>) => { a.tap(); }],
  ['leaving the screen', 'navigation', (a: ReturnType<typeof attempt>) => { a.controller.cancelForNavigation(); }],
  ['closing the controller', 'navigation', (a: ReturnType<typeof attempt>) => { a.controller.dispose(); }],
  ['a hidden page', 'hidden', () => {
    Object.defineProperty(document, 'visibilityState', { value: 'hidden', configurable: true });
    document.dispatchEvent(new Event('visibilitychange'));
    Reflect.deleteProperty(document, 'visibilityState');
  }],
] as const)('%s is a cancel with its cause', async (_name, cause, act) => {
  const a = attempt({ recording: true });
  try {
    a.tap();
    act(a);
    expect(a.mic().at(-1)).toEqual({ stage: 'cancelled', cause });
    expect(vi.getTimerCount()).toBe(0);
  } finally { a.close(); }
});

test.each(['track', 'context', 'worklet', 'consumer'] as const)(
  'a %s interruption is a cancel with that cause', async (reason) => {
    const a = attempt({ recording: true });
    try {
      a.tap();
      await a.open();
      a.interrupt(reason);
      await flush();
      expect(a.mic().at(-1)).toEqual({ stage: 'cancelled', cause: reason });
    } finally { a.close(); }
  });

// Mutation: copy the send error's message, or note the failure as a cancel.
test('a start request that cannot be sent is the begin step failing with no message', async () => {
  const a = attempt({ recording: true });
  try {
    a.transport.failBegin = true;
    a.tap();
    await a.open();
    await a.sound();
    expect(a.t.status.textContent).toBe('Recording could not start.');
    expect(a.mic().at(-1)).toEqual({ stage: 'begin', outcome: 'failed', error: 'other' });
  } finally { a.close(); }
});

// Mutation: note the start request only after the queued sound is sent.
test('a start request sent before its queued sound fails is one begin and then a cancel for sending', async () => {
  const a = attempt({ recording: true });
  try {
    a.tap();
    await a.open();
    a.transport.failAppend = true;
    await a.sound();
    expect(a.t.status.textContent).toBe('Recording could not start.');
    expect(a.transport.begins).toBe(1);
    expect(a.mic().slice(1)).toEqual([
      { stage: 'first-buffer' },
      { stage: 'begin', outcome: 'ok' },
      { stage: 'cancelled', cause: 'send' },
    ]);
  } finally { a.close(); }
});

test('sound that cannot be sent after the start is a cancel for sending', async () => {
  const a = attempt({ recording: true });
  try {
    a.tap();
    await a.open();
    await a.sound();
    a.transport.failAppend = true;
    await a.sound();
    expect(a.t.status.textContent).toBe('Recording stopped. Try again.');
    expect(a.mic().at(-1)).toEqual({ stage: 'cancelled', cause: 'send' });
  } finally { a.close(); }
});

// Mutation: let a throwing recorder escape into the controller.
test('a throwing recorder leaves dictation exactly as it is', async () => {
  const a = attempt({ recording: true, record: () => { throw new Error('test recorder failure'); } });
  try {
    a.tap();
    await a.open();
    await a.sound();
    expect(a.controller.state).toBe('recording');
    expect(a.transport.begins).toBe(1);
  } finally { a.close(); }
});

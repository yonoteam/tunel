// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest';
import {
  boundedContext, DICTATION_MARKER, DictationController, type DictationTarget,
} from '../src/dictation.js';
import type { CaptureSession } from '../src/audio-capture.js';
import './helpers/jsdom-ranges.js';
import { EditorView } from '@codemirror/view';
import { mountEditor, type EditorHandle } from '../src/editor/editor.js';
import type { ConnEvent } from '../src/conn.js';

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}

function pointer(type: string, pointerId = 7): PointerEvent {
  const event = new Event(type, { bubbles: true, cancelable: true }) as PointerEvent;
  Object.defineProperties(event, {
    pointerId: { value: pointerId }, isPrimary: { value: true }, button: { value: 0 },
  });
  return event;
}

type ComposerTarget = Extract<DictationTarget, { kind: 'composer' }>;

function target(value: string): ComposerTarget {
  const shell = document.createElement('section');
  shell.setAttribute('data-session', 'resident-a');
  const input = document.createElement('textarea');
  input.value = value;
  const button = document.createElement('button');
  const status = document.createElement('div');
  shell.append(input, button, status);
  document.body.append(shell);
  return { kind: 'composer', shell, input, button, status };
}

/** A tap on the microphone. */
function tap(controller: DictationController, t: DictationTarget, pointerId = 7): PointerEvent {
  const event = pointer('pointerdown', pointerId);
  controller.tap('resident-a', t, event);
  return event;
}

class FakeTransport {
  begins: Array<[string, string]> = [];
  chunks: Uint8Array[] = [];
  ready: string[] = [];
  finish = vi.fn(async () => {});
  cancel = vi.fn(async () => {});
  settle = vi.fn();
  begin(left: string, right: string): string { this.begins.push([left, right]); return 'nonce'; }
  acceptReady(token: string): void { this.ready.push(token); }
  append(chunk: Uint8Array): void { this.chunks.push(chunk); }
}

describe('DictationController', () => {
  beforeEach(() => { document.body.replaceChildren(); vi.useFakeTimers(); });
  afterEach(() => { vi.useRealTimers(); });

  test('starts capture synchronously but samples the selected path only once audio is producing', async () => {
    const ready = deferred<CaptureSession>();
    const interrupted = deferred<'track'>();
    let pcm!: (bytes: Uint8Array) => void;
    const stop = vi.fn(async () => {});
    const cancel = vi.fn(async () => {});
    const capture = vi.fn((onChunk: (bytes: Uint8Array) => void) => {
      pcm = onChunk;
      return ready.promise;
    });
    const transports: FakeTransport[] = [];
    const t = target('Before /srv/old path and x squared plus y squared after.');
    t.input.setSelectionRange(7, 20);
    const controller = new DictationController({
      conn: { sendDictateBegin: vi.fn(() => 'nonce'), retireDictation: vi.fn() }, capture,
      createTransport: () => { const made = new FakeTransport(); transports.push(made); return made; },
      requestId: () => 'request-1',
    });

    const down = tap(controller, t);
    expect(capture).toHaveBeenCalledTimes(1); // Capture must start in the synchronous gesture call stack.
    expect(down.defaultPrevented).toBe(true);
    expect(controller.state).toBe('acquiring-permission');
    expect(t.button.hasAttribute('data-recording')).toBe(false);
    // Preparing the microphone shows on the button, not as words.
    expect(t.button.hasAttribute('data-dictation-busy')).toBe(true);
    expect(t.status.textContent).toBe('');

    // Set the selection again while permission is pending. Dictation samples
    // it when the first PCM chunk arrives, not on pointer-down.
    t.input.setSelectionRange(7, 20);
    ready.resolve({ interrupted: interrupted.promise, stop, cancel });
    await Promise.resolve();
    expect(controller.state).toBe('acquiring-permission');
    pcm(new Uint8Array([1, 2, 3]));
    await Promise.resolve();

    expect(controller.state).toBe('recording');
    expect(t.button.hasAttribute('data-recording')).toBe(true);
    expect(t.button.hasAttribute('data-dictation-busy')).toBe(false);
    expect(t.input.readOnly).toBe(false);
    expect(transports[0]?.begins).toEqual([['Before ', ' and x squared plus y squared after.']]);
    expect(transports[0]?.chunks[0]).toEqual(new Uint8Array([1, 2, 3]));
    controller.accept({ kind: 'dictation-ready', modelId: 'resident-a', requestId: 'request-1', token: 'opaque' });
    expect(transports[0]?.ready).toEqual(['opaque']);
  });

  test('keeps exact anchors through two partials and an authoritative final without sending', async () => {
    const ready = deferred<CaptureSession>();
    const interrupted = deferred<'track'>();
    let pcm!: (bytes: Uint8Array) => void;
    const transport = new FakeTransport();
    const t = target('Use /home/mum/old folder; equation x squared plus y squared; keep this suffix.');
    const selected = '/home/mum/old folder; equation x squared plus y squared';
    const start = t.input.value.indexOf(selected);
    t.input.setSelectionRange(start, start + selected.length);
    const drafts: string[] = [];
    t.input.addEventListener('input', () => drafts.push(t.input.value));
    const controller = new DictationController({
      conn: { sendDictateBegin: vi.fn(() => 'nonce'), retireDictation: vi.fn() },
      capture: (cb) => { pcm = cb; return ready.promise; },
      createTransport: () => transport, requestId: () => 'request-1',
    });
    tap(controller, t);
    ready.resolve({ interrupted: interrupted.promise, stop: vi.fn(async () => {}), cancel: vi.fn(async () => {}) });
    await Promise.resolve(); pcm(new Uint8Array([1])); await Promise.resolve();

    const events: ConnEvent[] = [
      { kind: 'dictation-partial', modelId: 'resident-a', requestId: 'request-1', revision: 1,
        text: '/home/mum/new folder and x equals two', audioThroughMs: 1000 },
      { kind: 'dictation-partial', modelId: 'resident-a', requestId: 'request-1', revision: 2,
        text: '/home/mum/new folder and x equals two point five', audioThroughMs: 2000 },
      { kind: 'dictation-final', modelId: 'resident-a', requestId: 'request-1', revision: 3,
        text: '/home/mum/new-folder and x = 2.5' },
    ];
    for (const event of events) controller.accept(event);
    await Promise.resolve(); await Promise.resolve();

    expect(drafts).toEqual([
      `${DICTATION_MARKER}Use /home/mum/new folder and x equals two; keep this suffix.`,
      `${DICTATION_MARKER}Use /home/mum/new folder and x equals two point five; keep this suffix.`,
      `${DICTATION_MARKER}Use /home/mum/new-folder and x = 2.5; keep this suffix.`,
    ]);
    expect(t.input.selectionStart).toBe(`${DICTATION_MARKER}Use /home/mum/new-folder and x = 2.5`.length);
    expect(transport.settle).toHaveBeenCalledTimes(1);
    expect(controller.state).toBe('idle');
  });

  test('a second tap while permission is pending admits nothing and a late success shows nothing', async () => {
    const ready = deferred<CaptureSession>();
    const cancel = vi.fn(async () => {});
    const transport = new FakeTransport();
    const t = target('unchanged');
    const controller = new DictationController({
      conn: { sendDictateBegin: vi.fn(() => 'nonce'), retireDictation: vi.fn() },
      capture: () => ready.promise, createTransport: () => transport, requestId: () => 'request-1',
    });
    tap(controller, t);
    tap(controller, t);
    ready.resolve({ interrupted: new Promise(() => {}), stop: vi.fn(async () => {}), cancel });
    for (let i = 0; i < 4; i += 1) await Promise.resolve();
    expect(controller.state).toBe('idle');
    expect(transport.begins).toEqual([]);
    expect(cancel).toHaveBeenCalledTimes(1);
    expect(t.input.value).toBe('unchanged');
    expect(t.button.hasAttribute('data-recording')).toBe(false);
    expect(t.button.hasAttribute('data-dictation-busy')).toBe(false);
    expect(t.status.textContent).toBe('');
  });

  test('a second tap while permission is pending still reports a denial without exposing its error', async () => {
    const ready = deferred<CaptureSession>();
    const t = target('unchanged');
    const controller = new DictationController({
      conn: { sendDictateBegin: vi.fn(() => 'nonce'), retireDictation: vi.fn() },
      capture: () => ready.promise, createTransport: () => new FakeTransport(), requestId: () => 'request-1',
    });
    tap(controller, t);
    tap(controller, t);
    ready.reject(new DOMException('private browser detail', 'NotAllowedError'));
    await Promise.resolve(); await Promise.resolve();
    expect(t.status.textContent).toBe('Microphone access is off.');
    expect(t.status.textContent).not.toContain('private browser detail');
    expect(controller.state).toBe('idle');
  });

  test('an early-stop outcome cannot cross navigation or overwrite a subsequent tap', async () => {
    const first = deferred<CaptureSession>();
    const second = deferred<CaptureSession>();
    const firstCancel = vi.fn(async () => {});
    let call = 0;
    let pcm!: (bytes: Uint8Array) => void;
    const t = target('unchanged');
    const controller = new DictationController({
      conn: { sendDictateBegin: vi.fn(() => 'nonce'), retireDictation: vi.fn() },
      capture: (cb) => { call += 1; pcm = cb; return call === 1 ? first.promise : second.promise; },
      createTransport: () => new FakeTransport(), requestId: () => `request-${call}`,
    });
    tap(controller, t);
    tap(controller, t);
    tap(controller, t, 8);
    t.status.textContent = 'second tap';
    first.resolve({ interrupted: new Promise(() => {}), stop: vi.fn(async () => {}), cancel: firstCancel });
    await Promise.resolve(); await Promise.resolve();
    expect(firstCancel).toHaveBeenCalledTimes(1);
    expect(t.status.textContent).toBe('second tap');
    second.resolve({ interrupted: new Promise(() => {}), stop: vi.fn(async () => {}), cancel: vi.fn(async () => {}) });
    await Promise.resolve(); pcm(new Uint8Array([1])); await Promise.resolve();
    expect(controller.state).toBe('recording');
    controller.cancelForNavigation();

    const navigated = deferred<CaptureSession>();
    const t2 = target('another');
    const third = new DictationController({
      conn: { sendDictateBegin: vi.fn(() => 'nonce'), retireDictation: vi.fn() },
      capture: () => navigated.promise, createTransport: () => new FakeTransport(), requestId: () => 'request-nav',
    });
    tap(third, t2);
    tap(third, t2);
    third.cancelForNavigation();
    t2.status.textContent = 'new screen';
    const navCancel = vi.fn(async () => {});
    navigated.resolve({ interrupted: new Promise(() => {}), stop: vi.fn(async () => {}), cancel: navCancel });
    await Promise.resolve(); await Promise.resolve();
    expect(navCancel).toHaveBeenCalledTimes(1);
    expect(t2.status.textContent).toBe('new screen');
  });

  test('an early-release permission outcome cannot mutate after disposal', async () => {
    const ready = deferred<CaptureSession>();
    const cancel = vi.fn(async () => {});
    const t = target('unchanged');
    const controller = new DictationController({
      conn: { sendDictateBegin: vi.fn(() => 'nonce'), retireDictation: vi.fn() },
      capture: () => ready.promise, createTransport: () => new FakeTransport(), requestId: () => 'request-1',
    });
    tap(controller, t);
    tap(controller, t);
    controller.dispose();
    t.status.textContent = 'disposed surface';
    ready.resolve({ interrupted: new Promise(() => {}), stop: vi.fn(async () => {}), cancel });
    await Promise.resolve(); await Promise.resolve();
    expect(cancel).toHaveBeenCalledTimes(1);
    expect(t.status.textContent).toBe('disposed surface');
  });

  test('a second tap stops, finishes exactly once, then starts the final deadline', async () => {
    const stopDone = deferred<void>();
    const finishDone = deferred<void>();
    let pcm!: (bytes: Uint8Array) => void;
    const stop = vi.fn(() => stopDone.promise);
    const transport = new FakeTransport();
    transport.finish = vi.fn(() => finishDone.promise);
    const t = target('prefix selected suffix');
    t.input.setSelectionRange(7, 15);
    const controller = new DictationController({
      conn: { sendDictateBegin: vi.fn(() => 'nonce'), retireDictation: vi.fn() },
      capture: (cb) => { pcm = cb; return Promise.resolve({ interrupted: new Promise(() => {}), stop, cancel: vi.fn(async () => {}) }); },
      createTransport: () => transport, requestId: () => 'request-1',
    });
    tap(controller, t);
    await Promise.resolve(); pcm(new Uint8Array([1])); await Promise.resolve();
    tap(controller, t);
    tap(controller, t);
    expect(controller.state).toBe('finalizing');
    expect(t.button.hasAttribute('data-recording')).toBe(false);
    expect(t.button.hasAttribute('data-dictation-busy')).toBe(true);
    expect(stop).toHaveBeenCalledTimes(1);
    expect(transport.finish).not.toHaveBeenCalled();
    stopDone.resolve(); await Promise.resolve();
    expect(transport.finish).toHaveBeenCalledTimes(1);
    finishDone.resolve(); await Promise.resolve(); await Promise.resolve(); await Promise.resolve();
    vi.advanceTimersByTime(31_999);
    expect(transport.cancel).not.toHaveBeenCalled();
    vi.advanceTimersByTime(1);
    expect(transport.cancel).toHaveBeenCalledTimes(1);
    expect(t.status.textContent).toBe('Final check timed out. Edit the draft if needed.');
    expect(controller.state).toBe('idle');
  });

  test('a worklet flush PCM chunk is appended before the one transport Finish', async () => {
    let pcm!: (bytes: Uint8Array) => void;
    const transport = new FakeTransport();
    const order: string[] = [];
    transport.append = (chunk: Uint8Array) => { transport.chunks.push(chunk); order.push(`pcm:${chunk[0]}`); };
    transport.finish = vi.fn(async () => { order.push('finish'); });
    const stop = vi.fn(async () => { pcm(new Uint8Array([99])); order.push('flush-ack'); });
    const t = target('hello'); t.input.setSelectionRange(5, 5);
    const controller = new DictationController({
      conn: { sendDictateBegin: vi.fn(() => 'nonce'), retireDictation: vi.fn() },
      capture: (cb) => { pcm = cb; return Promise.resolve({ interrupted: new Promise(() => {}), stop, cancel: vi.fn(async () => {}) }); },
      createTransport: () => transport, requestId: () => 'request-1',
    });
    tap(controller, t);
    await Promise.resolve(); pcm(new Uint8Array([1])); await Promise.resolve();
    tap(controller, t);
    await Promise.resolve(); await Promise.resolve();
    expect(order).toEqual(['pcm:1', 'pcm:99', 'flush-ack', 'finish']);
    expect(stop).toHaveBeenCalledTimes(1);
    expect(transport.finish).toHaveBeenCalledTimes(1);
  });

  test.each(['track', 'context', 'worklet', 'consumer'] as const)(
    '%s interruption after readiness but before first PCM stops preparing and cannot later start', async (reason) => {
    const interruption = deferred<typeof reason>();
    let pcm!: (bytes: Uint8Array) => void;
    const cancel = vi.fn(async () => {});
    const transport = new FakeTransport();
    const t = target('hello');
    const controller = new DictationController({
      conn: { sendDictateBegin: vi.fn(() => 'nonce'), retireDictation: vi.fn() },
      capture: (cb) => { pcm = cb; return Promise.resolve({ interrupted: interruption.promise, stop: vi.fn(async () => {}), cancel }); },
      createTransport: () => transport, requestId: () => 'request-1',
    });
    tap(controller, t);
    await Promise.resolve();
    expect(t.status.textContent).toBe('');
    expect(t.button.hasAttribute('data-dictation-busy')).toBe(true);
    interruption.resolve(reason); await Promise.resolve();
    expect(controller.state).toBe('idle');
    expect(t.status.textContent).toBe('Recording stopped. Edit the draft if needed.');
    expect(cancel).toHaveBeenCalledTimes(1);
    pcm(new Uint8Array([7])); await Promise.resolve();
    expect(transport.begins).toEqual([]);
    expect(t.button.hasAttribute('data-recording')).toBe(false);
  });

  test.each(['navigation', 'dispose'] as const)(
    '%s clears the armed final-result deadline instead of leaving a guarded timer', async (terminal) => {
    let pcm!: (bytes: Uint8Array) => void;
    const transport = new FakeTransport();
    const t = target('hello');
    const controller = new DictationController({
      conn: { sendDictateBegin: vi.fn(() => 'nonce'), retireDictation: vi.fn() },
      capture: (cb) => { pcm = cb; return Promise.resolve({ interrupted: new Promise(() => {}), stop: vi.fn(async () => {}), cancel: vi.fn(async () => {}) }); },
      createTransport: () => transport, requestId: () => 'request-1',
    });
    tap(controller, t);
    await Promise.resolve(); pcm(new Uint8Array([1])); await Promise.resolve();
    tap(controller, t);
    for (let i = 0; i < 8; i += 1) await Promise.resolve();
    expect(vi.getTimerCount()).toBe(1);
    if (terminal === 'navigation') controller.cancelForNavigation();
    else controller.dispose();
    expect(vi.getTimerCount()).toBe(0);
    vi.advanceTimersByTime(30_000);
    expect(t.status.textContent).not.toBe('Final check timed out. Edit the draft if needed.');
  });

  // The finger is not held, so lifting it, or the browser taking the
  // pointer away, ends nothing.
  test.each(['pointerup', 'pointercancel', 'lostpointercapture'] as const)('%s does not end a recording', async (type) => {
    let pcm!: (bytes: Uint8Array) => void;
    const cancelCapture = vi.fn(async () => {});
    const transport = new FakeTransport();
    const t = target('hello'); t.input.setSelectionRange(5, 5);
    const controller = new DictationController({
      conn: { sendDictateBegin: vi.fn(() => 'nonce'), retireDictation: vi.fn() },
      capture: (cb) => { pcm = cb; return Promise.resolve({ interrupted: new Promise(() => {}), stop: vi.fn(async () => {}), cancel: cancelCapture }); },
      createTransport: () => transport, requestId: () => 'request-1',
    });
    tap(controller, t);
    await Promise.resolve(); pcm(new Uint8Array([1])); await Promise.resolve();
    t.button.dispatchEvent(pointer(type));
    t.button.dispatchEvent(pointer(type));
    expect(cancelCapture).not.toHaveBeenCalled();
    expect(transport.cancel).not.toHaveBeenCalled();
    expect(transport.finish).not.toHaveBeenCalled();
    expect(controller.state).toBe('recording');
    expect(t.button.hasAttribute('data-recording')).toBe(true);
  });

  test('no speech restores only an attempt with no partial; every failure retains visible words', async () => {
    let pcm!: (bytes: Uint8Array) => void;
    const transport = new FakeTransport();
    const t = target('abc OLD xyz'); t.input.setSelectionRange(4, 7);
    const controller = new DictationController({
      conn: { sendDictateBegin: vi.fn(() => 'nonce'), retireDictation: vi.fn() },
      capture: (cb) => { pcm = cb; return Promise.resolve({ interrupted: new Promise(() => {}), stop: vi.fn(async () => {}), cancel: vi.fn(async () => {}) }); },
      createTransport: () => transport, requestId: () => 'request-1',
    });
    tap(controller, t);
    await Promise.resolve(); pcm(new Uint8Array([1])); await Promise.resolve();
    controller.accept({ kind: 'dictation-partial', modelId: 'resident-a', requestId: 'request-1', revision: 2, text: 'NEW', audioThroughMs: 10 });
    controller.accept({ kind: 'dictation-failed', modelId: 'resident-a', requestId: 'request-1', stage: 'final', reason: 'timeout' });
    await Promise.resolve(); await Promise.resolve();
    expect(t.input.value).toBe(`${DICTATION_MARKER}abc NEW xyz`);
    expect(t.status.textContent).toBe('Final check timed out. Edit the draft if needed.');

    const t2 = target('abc OLD xyz'); t2.input.setSelectionRange(4, 7);
    const second = new DictationController({
      conn: { sendDictateBegin: vi.fn(() => 'nonce'), retireDictation: vi.fn() },
      capture: (cb) => { pcm = cb; return Promise.resolve({ interrupted: new Promise(() => {}), stop: vi.fn(async () => {}), cancel: vi.fn(async () => {}) }); },
      createTransport: () => new FakeTransport(), requestId: () => 'request-2',
    });
    tap(second, t2);
    await Promise.resolve(); pcm(new Uint8Array([1])); await Promise.resolve();
    second.accept({ kind: 'dictation-failed', modelId: 'resident-a', requestId: 'request-2', stage: 'final', reason: 'no_speech' });
    await Promise.resolve(); await Promise.resolve();
    expect(t2.input.value).toBe('abc OLD xyz');
    expect([t2.input.selectionStart, t2.input.selectionEnd]).toEqual([4, 7]);
    expect(t2.status.textContent).toBe('No speech detected.');

    const t3 = target('abc OLD xyz'); t3.input.setSelectionRange(4, 7);
    const third = new DictationController({
      conn: { sendDictateBegin: vi.fn(() => 'nonce'), retireDictation: vi.fn() },
      capture: (cb) => { pcm = cb; return Promise.resolve({ interrupted: new Promise(() => {}), stop: vi.fn(async () => {}), cancel: vi.fn(async () => {}) }); },
      createTransport: () => new FakeTransport(), requestId: () => 'request-3',
    });
    tap(third, t3);
    await Promise.resolve(); pcm(new Uint8Array([1])); await Promise.resolve();
    third.accept({ kind: 'dictation-partial', modelId: 'resident-a', requestId: 'request-3', revision: 1,
      text: 'VISIBLE', audioThroughMs: 10 });
    third.accept({ kind: 'dictation-failed', modelId: 'resident-a', requestId: 'request-3',
      stage: 'final', reason: 'no_speech' });
    await Promise.resolve(); await Promise.resolve();
    expect(t3.input.value).toBe(`${DICTATION_MARKER}abc VISIBLE xyz`);
    expect(t3.status.textContent).toBe('Final check failed. Edit the draft if needed.');
  });

  test('does not advertise a retry until a rejected recording has closed', async () => {
    const closeFirst = deferred<void>();
    const chunks: Array<(bytes: Uint8Array) => void> = [];
    const firstCancel = vi.fn(() => closeFirst.promise);
    let captureCalls = 0;
    const t = target('hello');
    const controller = new DictationController({
      conn: { sendDictateBegin: vi.fn(() => 'nonce'), retireDictation: vi.fn() },
      capture: (onChunk) => {
        chunks.push(onChunk);
        captureCalls += 1;
        return Promise.resolve({
          interrupted: new Promise(() => {}), stop: vi.fn(async () => {}),
          cancel: captureCalls === 1 ? firstCancel : vi.fn(async () => {}),
        });
      },
      createTransport: () => new FakeTransport(), requestId: () => `request-${captureCalls + 1}`,
    });

    tap(controller, t);
    await Promise.resolve(); chunks[0]!(new Uint8Array([1])); await Promise.resolve();
    controller.accept({ kind: 'dictation-failed', modelId: 'resident-a', requestId: 'request-1',
      stage: 'admission', reason: 'unavailable' });
    expect(firstCancel).toHaveBeenCalledTimes(1);
    expect(controller.state).toBe('finalizing');
    expect(t.status.textContent).toBe('');
    expect(t.button.hasAttribute('data-dictation-busy')).toBe(true);

    tap(controller, t, 8);
    expect(captureCalls).toBe(1);
    expect(t.status.textContent).toBe('');
    closeFirst.resolve();
    await Promise.resolve(); await Promise.resolve();
    expect(controller.state).toBe('idle');
    expect(t.status.textContent).toBe('Transcription failed. Try again.');

    tap(controller, t, 9);
    expect(captureCalls).toBe(2);
    await Promise.resolve(); chunks[1]!(new Uint8Array([2])); await Promise.resolve();
    expect(controller.state).toBe('recording');
    expect(t.status.textContent).toBe('');
  });

  test('filters wrong identity and non-increasing revisions, and navigation rejects late results', async () => {
    let pcm!: (bytes: Uint8Array) => void;
    const ids = ['request-1', 'request-2'];
    const t = target('A old Z'); t.input.setSelectionRange(2, 5);
    const controller = new DictationController({
      conn: { sendDictateBegin: vi.fn(() => 'nonce'), retireDictation: vi.fn() },
      capture: (cb) => { pcm = cb; return Promise.resolve({ interrupted: new Promise(() => {}), stop: vi.fn(async () => {}), cancel: vi.fn(async () => {}) }); },
      createTransport: () => new FakeTransport(), requestId: () => ids.shift()!,
    });
    tap(controller, t);
    await Promise.resolve(); pcm(new Uint8Array([1])); await Promise.resolve();
    const partial = (modelId: string, requestId: string, revision: number, text: string): ConnEvent =>
      ({ kind: 'dictation-partial', modelId, requestId, revision, text, audioThroughMs: 1 });
    controller.accept(partial('resident-b', 'request-1', 9, 'wrong model'));
    controller.accept(partial('resident-a', 'wrong', 9, 'wrong request'));
    controller.accept(partial('resident-a', 'request-1', 2, 'right'));
    controller.accept(partial('resident-a', 'request-1', 2, 'equal'));
    controller.accept(partial('resident-a', 'request-1', 1, 'lower'));
    expect(t.input.value).toBe(`${DICTATION_MARKER}A right Z`);
    controller.cancelForNavigation();
    controller.accept(partial('resident-a', 'request-1', 3, 'late'));
    expect(t.input.value).toBe(`${DICTATION_MARKER}A right Z`);

    tap(controller, t, 8);
    await Promise.resolve(); pcm(new Uint8Array([2])); await Promise.resolve();
    controller.accept(partial('resident-a', 'request-1', 4, 'older request'));
    expect(t.input.value).toBe(`${DICTATION_MARKER}A right Z`);
    controller.dispose();
    controller.accept(partial('resident-a', 'request-2', 1, 'after dispose'));
    expect(t.input.value).toBe(`${DICTATION_MARKER}A right Z`);
  });

  test('bounds nearest UTF-8 context without splitting a multi-byte character', () => {
    const left = `far-${'a'.repeat(4_094)}🙂NEAR`;
    const right = `NEAR🙂${'b'.repeat(4_094)}-far`;
    const boundedLeft = boundedContext(left, 'left');
    const boundedRight = boundedContext(right, 'right');
    expect(new TextEncoder().encode(boundedLeft).byteLength).toBeLessThanOrEqual(4_096);
    expect(new TextEncoder().encode(boundedRight).byteLength).toBeLessThanOrEqual(4_096);
    expect(boundedLeft.endsWith('🙂NEAR')).toBe(true);
    expect(boundedRight.startsWith('NEAR🙂')).toBe(true);
    expect(boundedLeft).not.toContain('\uFFFD');
    expect(boundedRight).not.toContain('\uFFFD');
  });

  test.each(['track', 'context', 'worklet', 'consumer'] as const)('%s interruption cancels capture and upload', async (reason) => {
    let pcm!: (bytes: Uint8Array) => void;
    const interruption = deferred<typeof reason>();
    const cancelCapture = vi.fn(async () => {});
    const transport = new FakeTransport();
    const t = target('hello'); t.input.setSelectionRange(5, 5);
    const controller = new DictationController({
      conn: { sendDictateBegin: vi.fn(() => 'nonce'), retireDictation: vi.fn() },
      capture: (cb) => { pcm = cb; return Promise.resolve({ interrupted: interruption.promise, stop: vi.fn(async () => {}), cancel: cancelCapture }); },
      createTransport: () => transport, requestId: () => 'request-1',
    });
    tap(controller, t);
    await Promise.resolve(); pcm(new Uint8Array([1])); await Promise.resolve();
    interruption.resolve(reason); await Promise.resolve();
    expect(cancelCapture).toHaveBeenCalledTimes(1);
    expect(transport.cancel).toHaveBeenCalledTimes(1);
    expect(controller.state).toBe('idle');
  });

  test('visibility loss cancels and an ordinary failure before a partial restores the selection', async () => {
    let visibility = 'visible';
    const visibilityDocument = new EventTarget() as Document;
    Object.defineProperty(visibilityDocument, 'visibilityState', { get: () => visibility });
    let pcm!: (bytes: Uint8Array) => void;
    const transport = new FakeTransport();
    const t = target('A selected Z'); t.input.setSelectionRange(2, 10);
    const controller = new DictationController({
      conn: { sendDictateBegin: vi.fn(() => 'nonce'), retireDictation: vi.fn() }, visibilityDocument,
      capture: (cb) => { pcm = cb; return Promise.resolve({ interrupted: new Promise(() => {}), stop: vi.fn(async () => {}), cancel: vi.fn(async () => {}) }); },
      createTransport: () => transport, requestId: () => 'request-1',
    });
    tap(controller, t);
    await Promise.resolve(); pcm(new Uint8Array([1])); await Promise.resolve();
    visibility = 'hidden'; visibilityDocument.dispatchEvent(new Event('visibilitychange'));
    expect(controller.state).toBe('idle');
    expect([t.input.selectionStart, t.input.selectionEnd]).toEqual([2, 10]);

    // An admission `busy` failure before any partial must restore the selection,
    // as visibility cancellation does.
    visibility = 'visible';
    const second = new DictationController({
      conn: { sendDictateBegin: vi.fn(() => 'nonce'), retireDictation: vi.fn() }, visibilityDocument,
      capture: (cb) => { pcm = cb; return Promise.resolve({ interrupted: new Promise(() => {}), stop: vi.fn(async () => {}), cancel: vi.fn(async () => {}) }); },
      createTransport: () => new FakeTransport(), requestId: () => 'request-2',
    });
    tap(second, t);
    await Promise.resolve(); pcm(new Uint8Array([1])); await Promise.resolve();
    second.accept({ kind: 'dictation-failed', modelId: 'resident-a', requestId: 'request-2', stage: 'admission', reason: 'busy' });
    expect(t.input.value).toBe('A selected Z');
    expect([t.input.selectionStart, t.input.selectionEnd]).toEqual([2, 10]);
  });

  test('120 seconds follows the ordinary finish path and capture interruption/visibility cancel', async () => {
    let pcm!: (bytes: Uint8Array) => void;
    const interruption = deferred<'context'>();
    const transport = new FakeTransport();
    const stop = vi.fn(async () => {});
    const cancel = vi.fn(async () => {});
    const t = target('hello'); t.input.setSelectionRange(5, 5);
    const controller = new DictationController({
      conn: { sendDictateBegin: vi.fn(() => 'nonce'), retireDictation: vi.fn() },
      capture: (cb) => { pcm = cb; return Promise.resolve({ interrupted: interruption.promise, stop, cancel }); },
      createTransport: () => transport, requestId: () => 'request-1',
    });
    tap(controller, t);
    await Promise.resolve(); pcm(new Uint8Array([1])); await Promise.resolve();
    vi.advanceTimersByTime(120_000); await Promise.resolve(); await Promise.resolve();
    expect(stop).toHaveBeenCalledTimes(1);
    expect(transport.finish).toHaveBeenCalledTimes(1);

    // An interruption after ordinary finish must not trigger another terminal operation.
    interruption.resolve('context'); await Promise.resolve();
    expect(cancel).not.toHaveBeenCalled();
    expect(transport.cancel).not.toHaveBeenCalled();
  });

  // Tapping the microphone sometimes moved the screen down and exposed the black
  // background, usually while the keyboard was visible.
  // Check that typing is blocked through `beforeinput`
  // without setting `readOnly`, which can dismiss the keyboard. This unit test
  // cannot observe the real keyboard.
  describe('blocking typing without readOnly', () => {
    function typed(input: HTMLTextAreaElement): InputEvent {
      const e = new InputEvent('beforeinput', { inputType: 'insertText', data: 'x', cancelable: true, bubbles: true });
      input.dispatchEvent(e);
      if (!e.defaultPrevented) input.value += 'x'; // Reproduce the browser default when the event is not cancelled.
      return e;
    }
    async function recording(value: string) {
      const ready = deferred<CaptureSession>();
      let pcm!: (bytes: Uint8Array) => void;
      const stopDone = deferred<void>();
      const transport = new FakeTransport();
      const t = target(value);
      t.input.setSelectionRange(0, value.length);
      const controller = new DictationController({
        conn: { sendDictateBegin: vi.fn(() => 'nonce'), retireDictation: vi.fn() },
        capture: (cb) => { pcm = cb; return ready.promise; },
        createTransport: () => transport, requestId: () => 'request-1',
      });
      tap(controller, t);
      expect(t.input.readOnly).toBe(false);
      ready.resolve({ interrupted: new Promise(() => {}), stop: vi.fn(() => stopDone.promise), cancel: vi.fn(async () => {}) });
      await Promise.resolve(); pcm(new Uint8Array([1])); await Promise.resolve();
      return { t, controller, stopDone };
    }

    test('recording never sets readOnly on the composer', async () => {
      const { t, controller, stopDone } = await recording('draft');
      expect(controller.state).toBe('recording');
      expect(t.input.readOnly).toBe(false);
      tap(controller, t);
      expect(controller.state).toBe('finalizing');
      expect(t.input.readOnly).toBe(false);
      stopDone.resolve(); await Promise.resolve();
      expect(t.input.readOnly).toBe(false);
    });

    test('typing while recording is cancelled and leaves the text as it was', async () => {
      const { t } = await recording('draft');
      const before = t.input.value;
      const e = typed(t.input);
      expect(e.defaultPrevented).toBe(true);
      expect(t.input.value).toBe(before);
    });

    test('typing works again once dictation ends', async () => {
      const { t, controller } = await recording('draft');
      controller.accept({ kind: 'dictation-final', modelId: 'resident-a', requestId: 'request-1', revision: 1, text: 'done' });
      await Promise.resolve(); await Promise.resolve();
      expect(controller.state).toBe('idle');
      const before = t.input.value;
      expect(typed(t.input).defaultPrevented).toBe(false);
      expect(t.input.value).toBe(`${before}x`);
    });

    test('typing works again after a hidden page cancels a recording', async () => {
      let visibility = 'visible';
      const visibilityDocument = new EventTarget() as Document;
      Object.defineProperty(visibilityDocument, 'visibilityState', { get: () => visibility });
      let pcm!: (bytes: Uint8Array) => void;
      const t = target('draft');
      const controller = new DictationController({
        conn: { sendDictateBegin: vi.fn(() => 'nonce'), retireDictation: vi.fn() }, visibilityDocument,
        capture: (cb) => { pcm = cb; return Promise.resolve({ interrupted: new Promise(() => {}), stop: vi.fn(async () => {}), cancel: vi.fn(async () => {}) }); },
        createTransport: () => new FakeTransport(), requestId: () => 'request-1',
      });
      tap(controller, t);
      await Promise.resolve(); pcm(new Uint8Array([1])); await Promise.resolve();
      expect(typed(t.input).defaultPrevented).toBe(true);
      visibility = 'hidden'; visibilityDocument.dispatchEvent(new Event('visibilitychange'));
      expect(controller.state).toBe('idle');
      expect(typed(t.input).defaultPrevented).toBe(false);
    });

    test('typing works again after dispose() mid-recording', async () => {
      const { t, controller } = await recording('draft');
      expect(typed(t.input).defaultPrevented).toBe(true);
      controller.dispose();
      expect(typed(t.input).defaultPrevented).toBe(false);
    });

    test('the partial text dictation writes still lands while typing is blocked', async () => {
      const { t, controller } = await recording('draft');
      controller.accept({ kind: 'dictation-partial', modelId: 'resident-a', requestId: 'request-1', revision: 1,
        text: 'spoken words', audioThroughMs: 500 });
      expect(typed(t.input).defaultPrevented).toBe(true);
      expect(t.input.value).toContain('spoken words');
    });
  });
  function recordingFakes() {
    let pcm!: (bytes: Uint8Array) => void;
    const transport = new FakeTransport();
    const stop = vi.fn(async () => {});
    const cancel = vi.fn(async () => {});
    const capture = vi.fn((cb: (bytes: Uint8Array) => void) => {
      pcm = cb;
      return Promise.resolve({ interrupted: new Promise<never>(() => {}), stop, cancel });
    });
    const controller = new DictationController({
      conn: { sendDictateBegin: vi.fn(() => 'nonce'), retireDictation: vi.fn() },
      capture, createTransport: () => transport, requestId: () => 'request-1',
    });
    return { controller, transport, stop, cancel, capture, pcm: (bytes: Uint8Array) => pcm(bytes) };
  }

  test.each(['hidden', 'navigation'] as const)('a repeated %s cancel acts once', async (signal) => {
    let visibility = 'visible';
    const visibilityDocument = new EventTarget() as Document;
    Object.defineProperty(visibilityDocument, 'visibilityState', { get: () => visibility });
    let pcm!: (bytes: Uint8Array) => void;
    const cancelCapture = vi.fn(async () => {});
    const transport = new FakeTransport();
    const t = target('hello'); t.input.setSelectionRange(5, 5);
    const controller = new DictationController({
      conn: { sendDictateBegin: vi.fn(() => 'nonce'), retireDictation: vi.fn() }, visibilityDocument,
      capture: (cb) => { pcm = cb; return Promise.resolve({ interrupted: new Promise(() => {}), stop: vi.fn(async () => {}), cancel: cancelCapture }); },
      createTransport: () => transport, requestId: () => 'request-1',
    });
    tap(controller, t);
    await Promise.resolve(); pcm(new Uint8Array([1])); await Promise.resolve();
    for (let i = 0; i < 2; i += 1) {
      if (signal === 'hidden') {
        visibility = 'hidden'; visibilityDocument.dispatchEvent(new Event('visibilitychange'));
      } else {
        controller.cancelForNavigation();
      }
    }
    expect(cancelCapture).toHaveBeenCalledTimes(1);
    expect(transport.cancel).toHaveBeenCalledTimes(1);
    expect(controller.state).toBe('idle');
  });

  test('a_second_tap_finishes_once', async () => {
    const f = recordingFakes();
    const t = target('hello'); t.input.setSelectionRange(5, 5);
    tap(f.controller, t);
    await Promise.resolve(); f.pcm(new Uint8Array([1])); await Promise.resolve();
    expect(f.controller.state).toBe('recording');
    // Another microphone is refused while this one records.
    const other = target('other');
    tap(f.controller, other, 9);
    expect(other.status.textContent).toBe('Transcription is busy.');
    expect(f.controller.state).toBe('recording');

    tap(f.controller, t, 8);
    tap(f.controller, t, 9);
    tap(f.controller, t, 10);
    for (let i = 0; i < 4; i += 1) await Promise.resolve();
    expect(f.stop).toHaveBeenCalledTimes(1);
    expect(f.transport.finish).toHaveBeenCalledTimes(1);
    expect(f.cancel).not.toHaveBeenCalled();
    expect(f.transport.cancel).not.toHaveBeenCalled();
    expect(f.capture).toHaveBeenCalledTimes(1);
    expect(f.controller.state).toBe('finalizing');
    expect(t.status.textContent).toBe('');
  });

  test('no_status_text_while_recording', async () => {
    const f = recordingFakes();
    const t = target('hello'); t.input.setSelectionRange(5, 5);
    t.status.textContent = 'No speech detected.';
    const seen: string[] = [];
    const look = () => seen.push(`${t.status.textContent}|${t.button.hasAttribute('data-dictation-busy') ? 'busy' : ''}|${t.button.hasAttribute('data-recording') ? 'rec' : ''}`);
    tap(f.controller, t); look();
    await Promise.resolve(); f.pcm(new Uint8Array([1])); await Promise.resolve(); look();
    f.controller.accept({ kind: 'dictation-partial', modelId: 'resident-a', requestId: 'request-1', revision: 1,
      text: ' world', audioThroughMs: 10 }); look();
    tap(f.controller, t, 8); look();
    for (let i = 0; i < 4; i += 1) await Promise.resolve();
    f.controller.accept({ kind: 'dictation-final', modelId: 'resident-a', requestId: 'request-1', revision: 2,
      text: ' world' });
    await Promise.resolve(); await Promise.resolve(); look();
    // An earlier failure is cleared by the next tap, and no state is said in words.
    expect(seen).toEqual(['|busy|', '||rec', '||rec', '|busy|', '||']);
    expect(f.controller.state).toBe('idle');
  });

  describe('the editor target', () => {
    const mounted: EditorHandle[] = [];
    afterEach(() => { while (mounted.length) mounted.pop()!.destroy(); });

    function editorTarget(text: string, caret: number, head = caret) {
      const host = document.createElement('div');
      const bar = document.createElement('div');
      const button = document.createElement('button');
      const status = document.createElement('div');
      bar.append(button, status);
      document.body.append(host, bar);
      const editor = mountEditor(host, { text, lang: 'plain', onDirty: () => {} });
      editor.finishLoading();
      mounted.push(editor);
      const view = EditorView.findFromDOM(host.querySelector('.cm-editor') as HTMLElement) as EditorView;
      view.dispatch({ selection: { anchor: caret, head } });
      const t: DictationTarget = { kind: 'editor', shell: host, editor, button, status };
      return { t, editor, view, host };
    }

    test('the_editor_target_inserts_at_the_cursor_without_focus_or_marker', async () => {
      // A CRLF file: the caret after "two" is editor position 7, where the
      // line break counts as one.
      const { t, editor, view, host } = editorTarget('one\r\ntwo three\r\nfour', 7);
      const outside = document.createElement('input');
      document.body.append(outside);
      outside.focus();
      const f = recordingFakes();
      tap(f.controller, t);
      await Promise.resolve(); f.pcm(new Uint8Array([1])); await Promise.resolve();
      expect(f.controller.state).toBe('recording');
      expect(f.transport.begins).toEqual([['one\ntwo', ' three\nfour']]);

      // Typing is held while the words arrive.
      const typing = new InputEvent('beforeinput', { inputType: 'insertText', data: 'x', cancelable: true, bubbles: true });
      host.querySelector('.cm-content')!.dispatchEvent(typing);
      expect(typing.defaultPrevented).toBe(true);

      f.controller.accept({ kind: 'dictation-partial', modelId: 'resident-a', requestId: 'request-1', revision: 1,
        text: ' big', audioThroughMs: 10 });
      expect(editor.text()).toBe('one\r\ntwo big three\r\nfour');
      // The caret follows the arriving words.
      expect(editor.selection()).toEqual({ from: 11, to: 11 });
      f.controller.accept({ kind: 'dictation-partial', modelId: 'resident-a', requestId: 'request-1', revision: 2,
        text: ' big red', audioThroughMs: 20 });
      expect(editor.text()).toBe('one\r\ntwo big red three\r\nfour');
      tap(f.controller, t, 8);
      for (let i = 0; i < 4; i += 1) await Promise.resolve();
      f.controller.accept({ kind: 'dictation-final', modelId: 'resident-a', requestId: 'request-1', revision: 3,
        text: ' big red fox\nand' });
      await Promise.resolve(); await Promise.resolve();
      expect(f.controller.state).toBe('idle');
      // The words land at the caret in the file's own line ends, with no
      // marker, and the caret ends after them.
      expect(editor.text()).toBe('one\r\ntwo big red fox\r\nand three\r\nfour');
      expect(editor.text()).not.toContain('[Phone dictation');
      expect(editor.selection()).toEqual({ from: 7 + ' big red fox\nand'.length, to: 7 + ' big red fox\nand'.length });
      expect(view.hasFocus).toBe(false);
      expect(document.activeElement).toBe(outside);
      expect(t.status.textContent).toBe('');
      const after = new InputEvent('beforeinput', { inputType: 'insertText', data: 'x', cancelable: true, bubbles: true });
      host.querySelector('.cm-content')!.dispatchEvent(after);
      expect(after.defaultPrevented).toBe(false);
    });

    test('a read-only editor takes no dictation', () => {
      const { t, editor } = editorTarget('one\ntwo', 3);
      editor.setReadOnly(true);
      const f = recordingFakes();
      tap(f.controller, t);
      expect(f.capture).not.toHaveBeenCalled();
      expect(f.controller.state).toBe('idle');
      expect(t.button.hasAttribute('data-dictation-busy')).toBe(false);
    });

    test('a failure before any words leaves the editor as it was', async () => {
      const { t, editor } = editorTarget('one\ntwo', 3);
      const f = recordingFakes();
      tap(f.controller, t);
      await Promise.resolve(); f.pcm(new Uint8Array([1])); await Promise.resolve();
      f.controller.accept({ kind: 'dictation-partial', modelId: 'resident-a', requestId: 'request-1', revision: 1,
        text: ' said', audioThroughMs: 10 });
      f.controller.accept({ kind: 'dictation-failed', modelId: 'resident-a', requestId: 'request-1',
        stage: 'final', reason: 'timeout' });
      await Promise.resolve(); await Promise.resolve();
      // Words already shown stay, as in the composer.
      expect(editor.text()).toBe('one said\ntwo');
      // A file is not a draft: the editor says the first sentence only.
      expect(t.status.textContent).toBe('Final check timed out.');

      const second = recordingFakes();
      tap(second.controller, t);
      await Promise.resolve(); second.pcm(new Uint8Array([1])); await Promise.resolve();
      second.controller.accept({ kind: 'dictation-failed', modelId: 'resident-a', requestId: 'request-1',
        stage: 'final', reason: 'no_speech' });
      await Promise.resolve(); await Promise.resolve();
      expect(editor.text()).toBe('one said\ntwo');
      expect(t.status.textContent).toBe('No speech detected.');
    });

    /** Partials arrive further apart than the editor's history joins
     *  changes, as on a phone. */
    async function dictateInto(t: DictationTarget, partials: string[]) {
      const f = recordingFakes();
      tap(f.controller, t);
      await Promise.resolve(); f.pcm(new Uint8Array([1])); await Promise.resolve();
      partials.forEach((text, i) => {
        vi.advanceTimersByTime(1_000);
        f.controller.accept({ kind: 'dictation-partial', modelId: 'resident-a', requestId: 'request-1',
          revision: i + 1, text, audioThroughMs: (i + 1) * 1_000 });
      });
      vi.advanceTimersByTime(1_000);
      return f;
    }

    test('one Undo takes back a whole dictation into the editor', async () => {
      const { t, editor } = editorTarget('one two', 3);
      const f = await dictateInto(t, [' big', ' big red']);
      tap(f.controller, t, 8);
      for (let i = 0; i < 4; i += 1) await Promise.resolve();
      f.controller.accept({ kind: 'dictation-final', modelId: 'resident-a', requestId: 'request-1', revision: 3,
        text: ' big red fox' });
      await Promise.resolve(); await Promise.resolve();
      expect(editor.text()).toBe('one big red fox two');
      expect(editor.undo()).toBe(true);
      expect(editor.text()).toBe('one two');
      expect(editor.undo()).toBe(false);
    });

    test('one Undo takes back the kept words of a failed dictation', async () => {
      const { t, editor } = editorTarget('one two', 3);
      const f = await dictateInto(t, [' big', ' big red']);
      f.controller.accept({ kind: 'dictation-failed', modelId: 'resident-a', requestId: 'request-1',
        stage: 'final', reason: 'timeout' });
      await Promise.resolve(); await Promise.resolve();
      expect(editor.text()).toBe('one big red two');
      expect(t.status.textContent).toBe('Final check timed out.');
      expect(editor.undo()).toBe(true);
      expect(editor.text()).toBe('one two');
      expect(editor.undo()).toBe(false);
    });

    test('a dictation started on a selection replaces it, and Undo brings it back', async () => {
      const { t, editor } = editorTarget('abc OLD xyz', 4, 7);
      const f = await dictateInto(t, ['NEW']);
      expect(f.transport.begins).toEqual([['abc ', ' xyz']]);
      expect(editor.text()).toBe('abc NEW xyz');
      expect(editor.selection()).toEqual({ from: 7, to: 7 });
      tap(f.controller, t, 8);
      for (let i = 0; i < 4; i += 1) await Promise.resolve();
      f.controller.accept({ kind: 'dictation-final', modelId: 'resident-a', requestId: 'request-1', revision: 2,
        text: 'NEWER' });
      await Promise.resolve(); await Promise.resolve();
      expect(editor.text()).toBe('abc NEWER xyz');
      expect(editor.selection()).toEqual({ from: 9, to: 9 });
      expect(editor.undo()).toBe(true);
      expect(editor.text()).toBe('abc OLD xyz');
    });

    test('an editor turned read-only under a recording says Recording stopped', async () => {
      const { t, editor } = editorTarget('one two', 3);
      const f = await dictateInto(t, [' big']);
      editor.setReadOnly(true);
      f.controller.accept({ kind: 'dictation-final', modelId: 'resident-a', requestId: 'request-1', revision: 2,
        text: ' big red' });
      await Promise.resolve(); await Promise.resolve();
      expect(f.controller.state).toBe('idle');
      expect(t.status.textContent).toBe('Recording stopped.');
      expect(f.transport.cancel).toHaveBeenCalledTimes(1);
      expect(editor.text()).not.toContain('red');
    });

    // Undo and redo by keyboard act on keydown, which the typing block does
    // not see. Under a recording they would move the text under its fixed
    // positions, as the Undo arrow would.
    // CodeMirror binds Mod to Ctrl off Apple platforms, as in jsdom, so the
    // Cmd row shows the text unchanged here with or without the guard.
    test.each([
      ['Ctrl-Z', { key: 'z', ctrlKey: true }], ['Cmd-Z', { key: 'z', metaKey: true }],
    ])('%s during a recording does nothing, and the final lands where the caret was', async (_name, keys) => {
      const { t, editor, host } = editorTarget('one two', 3);
      // An earlier edit, the one an undo would take back.
      editor.insertAtCursor(' typed');
      vi.advanceTimersByTime(1_000);
      const f = await dictateInto(t, [' big']);
      expect(editor.text()).toBe('one typed big two');
      const press = new KeyboardEvent('keydown', { ...keys, bubbles: true, cancelable: true });
      host.querySelector('.cm-content')!.dispatchEvent(press);
      expect(editor.text()).toBe('one typed big two');
      tap(f.controller, t, 8);
      for (let i = 0; i < 4; i += 1) await Promise.resolve();
      f.controller.accept({ kind: 'dictation-final', modelId: 'resident-a', requestId: 'request-1', revision: 2,
        text: ' big red' });
      await Promise.resolve(); await Promise.resolve();
      expect(editor.text()).toBe('one typed big red two');
      // Once the recording is over, the keyboard undoes again.
      const after = new KeyboardEvent('keydown', { key: 'z', ctrlKey: true, bubbles: true, cancelable: true });
      host.querySelector('.cm-content')!.dispatchEvent(after);
      expect(editor.text()).toBe('one typed two');
    });

    test('leaving the editor during a recording takes the unchecked words out first', async () => {
      const { t, editor } = editorTarget('one two', 3);
      const f = await dictateInto(t, [' big', ' big red']);
      expect(editor.isDirty()).toBe(true);
      f.controller.leaveEditor();
      expect(editor.text()).toBe('one two');
      expect(editor.isDirty()).toBe(false);
      expect(f.controller.state).toBe('idle');
      expect(f.cancel).toHaveBeenCalledTimes(1);
      expect(f.transport.cancel).toHaveBeenCalledTimes(1);
      // A late result has nowhere to go.
      f.controller.accept({ kind: 'dictation-final', modelId: 'resident-a', requestId: 'request-1', revision: 3,
        text: ' late' });
      expect(editor.text()).toBe('one two');
    });

    test('the composer keeps its full failure sentences', async () => {
      const comp = target('abc');
      const f = recordingFakes();
      tap(f.controller, comp);
      await Promise.resolve(); f.pcm(new Uint8Array([1])); await Promise.resolve();
      f.controller.accept({ kind: 'dictation-partial', modelId: 'resident-a', requestId: 'request-1', revision: 1,
        text: 'x', audioThroughMs: 10 });
      f.controller.accept({ kind: 'dictation-failed', modelId: 'resident-a', requestId: 'request-1',
        stage: 'final', reason: 'timeout' });
      await Promise.resolve(); await Promise.resolve();
      expect(comp.status.textContent).toBe('Final check timed out. Edit the draft if needed.');
    });

    test('belongsTo follows the editor on screen', async () => {
      const { t, editor } = editorTarget('one', 3);
      const f = recordingFakes();
      tap(f.controller, t);
      expect(f.controller.belongsTo({ kind: 'editor', modelId: 'resident-a', editor })).toBe(true);
      expect(f.controller.belongsTo({ kind: 'editor', modelId: 'resident-a', editor: null })).toBe(false);
      expect(f.controller.belongsTo({ kind: 'composer', modelId: 'resident-a' })).toBe(false);
      expect(f.controller.belongsTo(null)).toBe(false);
    });
  });
});

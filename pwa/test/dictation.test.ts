// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest';
import {
  boundedContext, DICTATION_MARKER, DictationController, type DictationTarget,
} from '../src/dictation.js';
import type { CaptureSession } from '../src/audio-capture.js';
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

function target(value: string): DictationTarget {
  const shell = document.createElement('section');
  shell.setAttribute('data-session', 'resident-a');
  const input = document.createElement('textarea');
  input.value = value;
  const button = document.createElement('button');
  const status = document.createElement('div');
  button.setPointerCapture = vi.fn();
  shell.append(input, button, status);
  document.body.append(shell);
  return { shell, input, button, status };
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

    const down = pointer('pointerdown');
    controller.pointerDown('resident-a', t, down);
    expect(capture).toHaveBeenCalledTimes(1); // same synchronous gesture stack
    expect(down.defaultPrevented).toBe(true);
    expect(t.button.setPointerCapture).toHaveBeenCalledWith(7);
    expect(controller.state).toBe('acquiring-permission');
    expect(t.button.hasAttribute('data-recording')).toBe(false);

    // Selection changes while permission/worklet readiness is pending. The
    // ready selection, not pointer-down's stale one, is the dictated span.
    t.input.setSelectionRange(7, 20);
    ready.resolve({ interrupted: interrupted.promise, stop, cancel });
    await Promise.resolve();
    expect(controller.state).toBe('acquiring-permission');
    pcm(new Uint8Array([1, 2, 3]));
    await Promise.resolve();

    expect(controller.state).toBe('recording');
    expect(t.button.hasAttribute('data-recording')).toBe(true);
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
    controller.pointerDown('resident-a', t, pointer('pointerdown'));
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

  test('release while permission is pending admits nothing and reports late success', async () => {
    const ready = deferred<CaptureSession>();
    const cancel = vi.fn(async () => {});
    const transport = new FakeTransport();
    const t = target('unchanged');
    const controller = new DictationController({
      conn: { sendDictateBegin: vi.fn(() => 'nonce'), retireDictation: vi.fn() },
      capture: () => ready.promise, createTransport: () => transport, requestId: () => 'request-1',
    });
    controller.pointerDown('resident-a', t, pointer('pointerdown'));
    t.button.dispatchEvent(pointer('pointerup'));
    ready.resolve({ interrupted: new Promise(() => {}), stop: vi.fn(async () => {}), cancel });
    for (let i = 0; i < 4; i += 1) await Promise.resolve();
    expect(controller.state).toBe('idle');
    expect(transport.begins).toEqual([]);
    expect(cancel).toHaveBeenCalledTimes(1);
    expect(t.input.value).toBe('unchanged');
    expect(t.button.hasAttribute('data-recording')).toBe(false);
    expect(t.status.textContent).toBe('Microphone ready — hold to dictate.');
  });

  test('release while permission is pending reports denial without exposing its error', async () => {
    const ready = deferred<CaptureSession>();
    const t = target('unchanged');
    const controller = new DictationController({
      conn: { sendDictateBegin: vi.fn(() => 'nonce'), retireDictation: vi.fn() },
      capture: () => ready.promise, createTransport: () => new FakeTransport(), requestId: () => 'request-1',
    });
    controller.pointerDown('resident-a', t, pointer('pointerdown'));
    t.button.dispatchEvent(pointer('pointerup'));
    ready.reject(new DOMException('private browser detail', 'NotAllowedError'));
    await Promise.resolve(); await Promise.resolve();
    expect(t.status.textContent).toBe('Microphone access is off.');
    expect(t.status.textContent).not.toContain('private browser detail');
    expect(controller.state).toBe('idle');
  });

  test('an early-release outcome cannot cross navigation or overwrite a subsequent press', async () => {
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
    controller.pointerDown('resident-a', t, pointer('pointerdown'));
    t.button.dispatchEvent(pointer('pointerup'));
    controller.pointerDown('resident-a', t, pointer('pointerdown', 8));
    expect(t.status.textContent).toBe('Preparing microphone…');
    first.resolve({ interrupted: new Promise(() => {}), stop: vi.fn(async () => {}), cancel: firstCancel });
    await Promise.resolve(); await Promise.resolve();
    expect(firstCancel).toHaveBeenCalledTimes(1);
    expect(t.status.textContent).toBe('Preparing microphone…');
    second.resolve({ interrupted: new Promise(() => {}), stop: vi.fn(async () => {}), cancel: vi.fn(async () => {}) });
    await Promise.resolve(); pcm(new Uint8Array([1])); await Promise.resolve();
    expect(t.status.textContent).toBe('Listening…');
    controller.cancelForNavigation();

    const navigated = deferred<CaptureSession>();
    const t2 = target('another');
    const third = new DictationController({
      conn: { sendDictateBegin: vi.fn(() => 'nonce'), retireDictation: vi.fn() },
      capture: () => navigated.promise, createTransport: () => new FakeTransport(), requestId: () => 'request-nav',
    });
    third.pointerDown('resident-a', t2, pointer('pointerdown'));
    t2.button.dispatchEvent(pointer('pointerup'));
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
    controller.pointerDown('resident-a', t, pointer('pointerdown'));
    t.button.dispatchEvent(pointer('pointerup'));
    controller.dispose();
    t.status.textContent = 'disposed surface';
    ready.resolve({ interrupted: new Promise(() => {}), stop: vi.fn(async () => {}), cancel });
    await Promise.resolve(); await Promise.resolve();
    expect(cancel).toHaveBeenCalledTimes(1);
    expect(t.status.textContent).toBe('disposed surface');
  });

  test('release stops, finishes exactly once, then starts the final deadline', async () => {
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
    controller.pointerDown('resident-a', t, pointer('pointerdown'));
    await Promise.resolve(); pcm(new Uint8Array([1])); await Promise.resolve();
    t.button.dispatchEvent(pointer('pointerup'));
    t.button.dispatchEvent(pointer('pointerup'));
    expect(controller.state).toBe('finalizing');
    expect(t.button.hasAttribute('data-recording')).toBe(false);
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
    controller.pointerDown('resident-a', t, pointer('pointerdown'));
    await Promise.resolve(); pcm(new Uint8Array([1])); await Promise.resolve();
    t.button.dispatchEvent(pointer('pointerup'));
    await Promise.resolve(); await Promise.resolve();
    expect(order).toEqual(['pcm:1', 'pcm:99', 'flush-ack', 'finish']);
    expect(stop).toHaveBeenCalledTimes(1);
    expect(transport.finish).toHaveBeenCalledTimes(1);
  });

  test.each(['track', 'context', 'worklet', 'consumer'] as const)(
    '%s interruption after readiness but before first PCM leaves Preparing and cannot later start', async (reason) => {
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
    controller.pointerDown('resident-a', t, pointer('pointerdown'));
    await Promise.resolve();
    expect(t.status.textContent).toBe('Preparing microphone…');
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
    controller.pointerDown('resident-a', t, pointer('pointerdown'));
    await Promise.resolve(); pcm(new Uint8Array([1])); await Promise.resolve();
    t.button.dispatchEvent(pointer('pointerup'));
    for (let i = 0; i < 8; i += 1) await Promise.resolve();
    expect(vi.getTimerCount()).toBe(1);
    if (terminal === 'navigation') controller.cancelForNavigation();
    else controller.dispose();
    expect(vi.getTimerCount()).toBe(0);
    vi.advanceTimersByTime(30_000);
    expect(t.status.textContent).not.toBe('Final check timed out. Edit the draft if needed.');
  });

  test.each(['pointercancel', 'lostpointercapture'] as const)('%s cancels once', async (type) => {
    let pcm!: (bytes: Uint8Array) => void;
    const cancelCapture = vi.fn(async () => {});
    const transport = new FakeTransport();
    const t = target('hello'); t.input.setSelectionRange(5, 5);
    const controller = new DictationController({
      conn: { sendDictateBegin: vi.fn(() => 'nonce'), retireDictation: vi.fn() },
      capture: (cb) => { pcm = cb; return Promise.resolve({ interrupted: new Promise(() => {}), stop: vi.fn(async () => {}), cancel: cancelCapture }); },
      createTransport: () => transport, requestId: () => 'request-1',
    });
    controller.pointerDown('resident-a', t, pointer('pointerdown'));
    await Promise.resolve(); pcm(new Uint8Array([1])); await Promise.resolve();
    t.button.dispatchEvent(pointer(type));
    t.button.dispatchEvent(pointer(type));
    expect(cancelCapture).toHaveBeenCalledTimes(1);
    expect(transport.cancel).toHaveBeenCalledTimes(1);
    expect(controller.state).toBe('idle');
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
    controller.pointerDown('resident-a', t, pointer('pointerdown'));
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
    second.pointerDown('resident-a', t2, pointer('pointerdown'));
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
    third.pointerDown('resident-a', t3, pointer('pointerdown'));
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

    controller.pointerDown('resident-a', t, pointer('pointerdown'));
    await Promise.resolve(); chunks[0]!(new Uint8Array([1])); await Promise.resolve();
    controller.accept({ kind: 'dictation-failed', modelId: 'resident-a', requestId: 'request-1',
      stage: 'admission', reason: 'unavailable' });
    expect(firstCancel).toHaveBeenCalledTimes(1);
    expect(controller.state).toBe('finalizing');
    expect(t.status.textContent).toBe('Finishing…');

    controller.pointerDown('resident-a', t, pointer('pointerdown', 8));
    expect(captureCalls).toBe(1);
    closeFirst.resolve();
    await Promise.resolve(); await Promise.resolve();
    expect(controller.state).toBe('idle');
    expect(t.status.textContent).toBe('Transcription failed. Try again.');

    controller.pointerDown('resident-a', t, pointer('pointerdown', 9));
    expect(captureCalls).toBe(2);
    await Promise.resolve(); chunks[1]!(new Uint8Array([2])); await Promise.resolve();
    expect(controller.state).toBe('recording');
    expect(t.status.textContent).toBe('Listening…');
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
    controller.pointerDown('resident-a', t, pointer('pointerdown'));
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

    controller.pointerDown('resident-a', t, pointer('pointerdown', 8));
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
    controller.pointerDown('resident-a', t, pointer('pointerdown'));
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
    controller.pointerDown('resident-a', t, pointer('pointerdown'));
    await Promise.resolve(); pcm(new Uint8Array([1])); await Promise.resolve();
    visibility = 'hidden'; visibilityDocument.dispatchEvent(new Event('visibilitychange'));
    expect(controller.state).toBe('idle');
    expect([t.input.selectionStart, t.input.selectionEnd]).toEqual([2, 10]);

    // A new controller verifies the server's non-no-speech failure before any
    // partial takes the same restore branch.
    visibility = 'visible';
    const second = new DictationController({
      conn: { sendDictateBegin: vi.fn(() => 'nonce'), retireDictation: vi.fn() }, visibilityDocument,
      capture: (cb) => { pcm = cb; return Promise.resolve({ interrupted: new Promise(() => {}), stop: vi.fn(async () => {}), cancel: vi.fn(async () => {}) }); },
      createTransport: () => new FakeTransport(), requestId: () => 'request-2',
    });
    second.pointerDown('resident-a', t, pointer('pointerdown'));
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
    controller.pointerDown('resident-a', t, pointer('pointerdown'));
    await Promise.resolve(); pcm(new Uint8Array([1])); await Promise.resolve();
    vi.advanceTimersByTime(120_000); await Promise.resolve(); await Promise.resolve();
    expect(stop).toHaveBeenCalledTimes(1);
    expect(transport.finish).toHaveBeenCalledTimes(1);

    // An interruption resolving after the ordinary finish cannot turn it into
    // a second terminal operation.
    interruption.resolve('context'); await Promise.resolve();
    expect(cancel).not.toHaveBeenCalled();
    expect(transport.cancel).not.toHaveBeenCalled();
  });

  // Operator, 2026-10-25: "Sometimes, when tapping the audio button (the microphone), the screen
  // moves down (usually when the keyboard is visible) showing the same black background."
  // Quantities (the keyboard itself is unobservable off-device): readOnly, beforeinput's effect on value.
  describe('blocking typing without readOnly', () => {
    function typed(input: HTMLTextAreaElement): InputEvent {
      const e = new InputEvent('beforeinput', { inputType: 'insertText', data: 'x', cancelable: true, bubbles: true });
      input.dispatchEvent(e);
      if (!e.defaultPrevented) input.value += 'x'; // what the browser does when nobody cancels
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
      controller.pointerDown('resident-a', t, pointer('pointerdown'));
      expect(t.input.readOnly).toBe(false);
      ready.resolve({ interrupted: new Promise(() => {}), stop: vi.fn(() => stopDone.promise), cancel: vi.fn(async () => {}) });
      await Promise.resolve(); pcm(new Uint8Array([1])); await Promise.resolve();
      return { t, controller, stopDone };
    }

    test('recording never sets readOnly on the composer', async () => {
      const { t, controller, stopDone } = await recording('draft');
      expect(controller.state).toBe('recording');
      expect(t.input.readOnly).toBe(false);
      t.button.dispatchEvent(pointer('pointerup'));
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

    test.each(['pointercancel', 'lostpointercapture'] as const)(
      'typing works again after %s cancels a recording', async (type) => {
      const { t, controller } = await recording('draft');
      expect(typed(t.input).defaultPrevented).toBe(true);
      t.button.dispatchEvent(pointer(type));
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
});

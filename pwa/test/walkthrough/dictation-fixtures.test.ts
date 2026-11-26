// @vitest-environment jsdom
import { spawn } from 'node:child_process';
import { existsSync, mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { expect, test } from 'vitest';
import {
  cleanupDeterministicMicrophonesForTest,
  installDeterministicMicrophone,
} from './fixtures/fake-media.js';
import { fakeAsrControl, until } from './server.js';

test('overlapping microphone fixtures restore out of order without contaminating the newest owner', () => {
  const originalAudio = Object.getOwnPropertyDescriptor(globalThis, 'AudioContext');
  const originalWorklet = Object.getOwnPropertyDescriptor(globalThis, 'AudioWorkletNode');
  const originalMedia = Object.getOwnPropertyDescriptor(navigator, 'mediaDevices');
  const first = installDeterministicMicrophone({ pcmBytes: 16_000 });
  const firstAudio = globalThis.AudioContext;
  const second = installDeterministicMicrophone({ pcmBytes: 32_000 });
  const secondAudio = globalThis.AudioContext;
  expect(secondAudio).not.toBe(firstAudio);

  first.restore();
  expect(globalThis.AudioContext).toBe(secondAudio);
  second.restore();
  expect(Object.getOwnPropertyDescriptor(globalThis, 'AudioContext')).toEqual(originalAudio);
  expect(Object.getOwnPropertyDescriptor(globalThis, 'AudioWorkletNode')).toEqual(originalWorklet);
  expect(Object.getOwnPropertyDescriptor(navigator, 'mediaDevices')).toEqual(originalMedia);
});

test('module cleanup is idempotent and deletes properties that were originally absent', () => {
  const original = Object.getOwnPropertyDescriptor(globalThis, 'AudioContext');
  delete (globalThis as unknown as Record<string, unknown>).AudioContext;
  const fixture = installDeterministicMicrophone();
  expect(Object.prototype.hasOwnProperty.call(globalThis, 'AudioContext')).toBe(true);
  cleanupDeterministicMicrophonesForTest();
  cleanupDeterministicMicrophonesForTest();
  expect(Object.prototype.hasOwnProperty.call(globalThis, 'AudioContext')).toBe(false);
  fixture.restore();
  if (original) Object.defineProperty(globalThis, 'AudioContext', original);
});

test('a failed audio gate ends the press and is thrown by the story that pressed, never left unhandled', async () => {
  const microphone = installDeterministicMicrophone();
  microphone.holdAudioUntil(() => Promise.reject(new Error('the speech service never answered')));
  const Worklet = globalThis.AudioWorkletNode as unknown as new () => {
    port: { addEventListener(type: string, listener: (event: MessageEvent) => void): void; start(): void };
  };
  const node = new Worklet();
  const seen: string[] = [];
  node.port.addEventListener('message', (event) => { seen.push((event.data as { type: string }).type); });
  node.port.start();
  await until('the press ends as a worklet failure', () => seen.includes('error'), 2_000);
  expect(seen).toEqual(['ready', 'pcm', 'error']);
  expect(() => microphone.restore()).toThrow('the speech service never answered');
  // The pressing story reports the failure during restore, once.
  expect(() => cleanupDeterministicMicrophonesForTest()).not.toThrow();
});

test('fake-ASR control buffers a fragmented line and rejects refusal, EOF, and deadline', async () => {
  const dir = mkdtempSync(path.join(tmpdir(), 'tunel-asr-control-'));
  const socket = path.join(dir, 'asr.sock');
  const control = path.join(dir, 'control.sock');
  const journal = path.join(dir, 'journal.jsonl');
  const child = spawn(process.execPath, [path.join(import.meta.dirname, 'fixtures/fake-asr.mjs'),
    '--socket', socket, '--control', control, '--journal', journal, '--mode', 'ordinary'],
  { stdio: 'ignore' });
  try {
    await until('standalone fake ASR control socket', () => existsSync(control), 2_000);
    await expect(fakeAsrControl(control, { cmd: 'test-fragmented' }, 100))
      .resolves.toMatchObject({ ok: true, fragmented: true });
    await expect(fakeAsrControl(control, { cmd: 'test-refused' }, 100)).rejects.toThrow('refused');
    await expect(fakeAsrControl(control, { cmd: 'test-eof' }, 100)).rejects.toThrow('complete reply');
    await expect(fakeAsrControl(control, { cmd: 'test-stall' }, 20)).rejects.toThrow('timed out');
  } finally {
    child.kill('SIGTERM');
    rmSync(dir, { recursive: true, force: true });
  }
});

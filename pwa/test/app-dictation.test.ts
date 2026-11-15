// @vitest-environment jsdom
import { afterEach, beforeEach, expect, test, vi } from 'vitest';
import 'fake-indexeddb/auto';
import type { CaptureSession } from '../src/audio-capture.js';
import type { ConnEvent } from '../src/conn.js';
import type { Handlers } from '../src/views/types.js';
import { generateDeviceKeys } from '../src/identity.js';
import { TraceCache } from '../src/cache.js';
import type { Frame } from '../src/wire.js';

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}

const mocks = vi.hoisted(() => ({
  onCb: undefined as ((event: ConnEvent) => void) | undefined,
  renderWorkspaces: vi.fn(),
  startCapture: vi.fn<(onChunk: (bytes: Uint8Array) => void) => Promise<CaptureSession>>(),
}));

// The real module's other exports stay: the session view imports
// `MEDIA_SETTLED_EVENT` from it, and only the capture itself is faked here.
vi.mock('../src/audio-capture.js', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../src/audio-capture.js')>()),
  startPcmCapture: (onChunk: (bytes: Uint8Array) => void) => mocks.startCapture(onChunk),
}));

vi.mock('../src/conn.js', () => ({
  Conn: class {
    on(cb: (event: ConnEvent) => void): void { mocks.onCb = cb; }
    resume(): Promise<void> { return Promise.resolve(); }
    subscribe(): void {}
    setPushSubscription(): void {}
    dispose(): void {}
  },
}));

vi.mock('../src/views/workspaces.js', () => ({ renderWorkspaces: mocks.renderWorkspaces }));

document.body.innerHTML = '<div id="app"></div>';

function pointer(type: string): PointerEvent {
  const event = new Event(type, { bubbles: true, cancelable: true }) as PointerEvent;
  Object.defineProperties(event, {
    pointerId: { value: 4 }, isPrimary: { value: true }, button: { value: 0 },
  });
  return event;
}

function handlers(): Handlers {
  const call = mocks.renderWorkspaces.mock.calls.at(-1);
  if (!call) throw new Error('the workspace landing never rendered');
  return call[2] as Handlers;
}

async function openApp(): Promise<{
  root: HTMLElement; h: Handlers; stop(): void;
}> {
  const { run, initialStartup } = await import('../src/app.js');
  await initialStartup;
  const root = document.createElement('div');
  document.body.append(root);
  const keys = generateDeviceKeys();
  const state = { serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://10.7.0.1/ws' };
  const app = await run(state, keys, new TraceCache(32), root);
  const h = handlers();
  const frame: Frame = {
    v: 1, channel: 'control', seq: 1, ts: 1_700_000_000_000, type: 'models',
    content_type: 'application/json', body: { models: [{
      id: 'resident-a', name: 'Resident A', state: 'running', last_activity: 1_700_000_000_000,
      workspace_id: 'ws-a', workspace_label: 'repo', origin: 'operator',
      capabilities: { coordinator: false, can_spawn: false }, execution_kind: 'independent',
      execution_owner_id: 'resident-a', authority_owner_id: 'resident-a', execution_scope: 'owner-unit',
      native_capabilities: {
        direct_input: false, cooperative_cancel: false, context_usage: false,
        model_selection: false, compaction: false, file_root: false,
      },
    }] },
  };
  mocks.onCb!({ kind: 'frame', frame });
  h.onOpenModel('resident-a');
  return { root, h, stop: app.stop };
}

beforeEach(() => {
  mocks.onCb = undefined;
  mocks.renderWorkspaces.mockClear();
  mocks.startCapture.mockReset();
});

afterEach(() => {
  for (const root of document.body.querySelectorAll('body > div:not(#app)')) root.remove();
});

test.each(['success', 'denial'] as const)(
  'the real Spawned navigation invalidates a released pending permission %s', async (outcome) => {
    const permission = deferred<CaptureSession>();
    const cancel = vi.fn(async () => {});
    mocks.startCapture.mockReturnValue(permission.promise);
    const app = await openApp();
    const dictate = app.root.querySelector('[data-dictate]') as HTMLButtonElement;
    const status = app.root.querySelector('[data-dictation-status]') as HTMLElement;
    dictate.setPointerCapture = vi.fn();
    dictate.dispatchEvent(pointer('pointerdown'));
    dictate.dispatchEvent(pointer('pointerup'));

    app.h.onOpenSpawnedPane?.('resident-a');
    const spawned = app.root.querySelector('[data-spawned-pane]') as HTMLElement;
    expect(spawned.hidden).toBe(false);
    const focus = document.createElement('button');
    spawned.appendChild(focus);
    focus.focus();
    status.textContent = 'hidden composer marker';

    if (outcome === 'success') {
      permission.resolve({ interrupted: new Promise(() => {}), stop: vi.fn(async () => {}), cancel });
    } else {
      permission.reject(new DOMException('private detail', 'NotAllowedError'));
    }
    await Promise.resolve(); await Promise.resolve();
    expect(status.textContent).toBe('hidden composer marker');
    expect(document.activeElement).toBe(focus);
    if (outcome === 'success') expect(cancel).toHaveBeenCalledTimes(1);
    app.stop();
  },
);

test('an ordinary same-composer app rerender preserves the permitted late outcome', async () => {
  const permission = deferred<CaptureSession>();
  const cancel = vi.fn(async () => {});
  mocks.startCapture.mockReturnValue(permission.promise);
  const app = await openApp();
  const dictate = app.root.querySelector('[data-dictate]') as HTMLButtonElement;
  const status = app.root.querySelector('[data-dictation-status]') as HTMLElement;
  dictate.setPointerCapture = vi.fn();
  dictate.dispatchEvent(pointer('pointerdown'));
  dictate.dispatchEvent(pointer('pointerup'));

  // This takes the production connection-event/rerender path while leaving
  // the ordinary resident composer as the route owner.
  mocks.onCb!({ kind: 'heartbeat-ok' });
  expect(app.root.querySelector('[data-dictation-status]')).toBe(status);
  permission.resolve({ interrupted: new Promise(() => {}), stop: vi.fn(async () => {}), cancel });
  // Readiness is reported only after the first capture has actually closed,
  // so an immediate retry cannot overlap WebKit's AudioContext cleanup.
  for (let i = 0; i < 4; i += 1) await Promise.resolve();
  expect(status.textContent).toBe('Microphone ready — hold to dictate.');
  expect(cancel).toHaveBeenCalledTimes(1);
  app.stop();
});

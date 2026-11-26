// @vitest-environment jsdom
// Verify chat receipts through the app's connection callback and rendered session
// state. A missed receipt replayed as history must update the same state as a live
// receipt. Multiple sends for one model must retain separate outcomes.
//
// Mock transport and views to exercise this wiring directly. Return distinct counter
// nonces from `sendChat` so stale-receipt tests exercise correlation without requiring
// cryptographic randomness.
import { test, expect, vi, beforeEach, afterEach } from 'vitest';
import { stopsAppsAfterEach } from './helpers/stop-apps.js';
import 'fake-indexeddb/auto';
import type { ConnEvent } from '../src/conn.js';
import { generateDeviceKeys } from '../src/identity.js';
import { TraceCache } from '../src/cache.js';
import type { Frame } from '../src/wire.js';
import { modelsFrame } from './helpers/app-frames.js';
import type { Handlers } from '../src/views/types.js';
import type { SessionState } from '../src/views/session.js';
import type { ActivityRow } from '../src/model/types.js';
import { CHAT_RECEIPT_TIMEOUT_MS } from '../src/model/chat.js';
import { chatFailureRow } from '../src/views/session-parts.js';
import { restoreUndeliveredDraft } from '../src/views/session-shell.js';

document.body.innerHTML = '<div id="app"></div>';

const mocks = vi.hoisted(() => ({
  onCb: undefined as ((e: ConnEvent) => void) | undefined,
  renderWorkspaces: vi.fn(),
  renderSession: vi.fn(),
  sentChat: [] as { modelId: string; text: string; nonce: string; nativeGeneration?: number }[],
  sentNativeCancels: [] as { modelId: string; generation: number; nonce: string }[],
  sentFinishedIds: [] as { topId: string; ids: string[]; nonce: string }[],
  sentStops: [] as string[],
  subscriptions: [] as { channel: string; mode: string }[],
  nonceCounter: 0,
  dictationAccepted: [] as ConnEvent[],
  dictationPointers: [] as unknown[][],
  dictationDisposed: 0,
  linkDown: false,
}));

vi.mock('../src/dictation.js', () => ({
  DictationController: class {
    tap(...args: unknown[]): void { mocks.dictationPointers.push(args); }
    accept(event: ConnEvent): void { mocks.dictationAccepted.push(event); }
    cancelForNavigation(): void {}
    belongsTo(): boolean { return true; }
    dispose(): void { mocks.dictationDisposed += 1; }
  },
}));

vi.mock('../src/conn.js', () => ({
  Conn: class {
    // Gap tracking is outside this connection mock.
    noteEvicted(): void {}
    on(cb: (e: ConnEvent) => void): void { mocks.onCb = cb; }
    resume(): Promise<void> { return Promise.resolve(); }
    subscribe(channel: string, mode: string): void { mocks.subscriptions.push({ channel, mode }); }
    setPushSubscription(): void {}
    sendChat(modelId: string, text: string, nativeGeneration?: number): string | null {
      if (mocks.linkDown) return null;
      const nonce = `n${++mocks.nonceCounter}`;
      mocks.sentChat.push({ modelId, text, nonce,
        ...(nativeGeneration !== undefined ? { nativeGeneration } : {}) });
      return nonce;
    }
    sendCancelNative(modelId: string, generation: number): string {
      const nonce = `nc${++mocks.nonceCounter}`;
      mocks.sentNativeCancels.push({ modelId, generation, nonce });
      mocks.onCb!({
        kind: 'native-cancel', modelId, nativeGeneration: generation,
        nonce, state: 'pending',
      });
      return nonce;
    }
    sendFinishedChildrenIds(topId: string, ids: readonly string[]): string {
      const nonce = `finished${++mocks.nonceCounter}`;
      mocks.sentFinishedIds.push({ topId, ids: [...ids], nonce });
      mocks.onCb!({ kind: 'finished-children-started', nonce,
        request: { kind: 'ids', topId, ids: [...ids] } });
      return nonce;
    }
    sendFinishedChildrenList(parentId: string, topId = parentId, after?: string): string {
      const nonce = `finished${++mocks.nonceCounter}`;
      mocks.onCb!({ kind: 'finished-children-started', nonce,
        request: { kind: 'list', parentId, topId,
          ...(after !== undefined ? { after } : {}) } });
      return nonce;
    }
    sendStop(modelId: string): string { mocks.sentStops.push(modelId); return ''; }
    sendResume(): string { return ''; }
    sendBrowse(): void {}
    sendLaunch(): string { return ''; }
    sendForget(): string { return ''; }
    hasPendingForget(): boolean { return false; }
    sendNotify(): void {}
    expandGap(): void {}
    dispose(): void {}
  },
}));

vi.mock('../src/views/workspaces.js', () => ({ renderWorkspaces: mocks.renderWorkspaces }));
vi.mock('../src/views/session.js', () => ({ renderSession: mocks.renderSession }));

beforeEach(() => {
  mocks.onCb = undefined;
  mocks.sentChat = [];
  mocks.sentNativeCancels = [];
  mocks.sentFinishedIds = [];
  mocks.sentStops = [];
  mocks.subscriptions = [];
  mocks.nonceCounter = 0;
  mocks.dictationAccepted = [];
  mocks.dictationPointers = [];
  mocks.dictationDisposed = 0;
  mocks.linkDown = false;
  mocks.renderWorkspaces.mockClear();
  mocks.renderSession.mockClear();
  // Use the fake clock to execute the render scheduled by `render-schedule.ts`.
  vi.useFakeTimers();
});

afterEach(() => { vi.useRealTimers(); });

const opened = stopsAppsAfterEach();

function ownerAndNativeModelsFrame(generation: number, seq: number): Frame {
  const common = {
    workspace_id: 'ws-a', workspace_label: 'repo', last_activity: 1_700_000_000_000,
    capabilities: { coordinator: false, can_spawn: false },
  };
  return {
    v: 1, channel: 'control', seq, ts: 1_700_000_000_000 + seq, type: 'models',
    content_type: 'application/json',
    body: { models: [
      { ...common, id: 'owner-1', name: 'Coordinator', state: 'running', origin: 'operator',
        execution_kind: 'independent', execution_owner_id: 'owner-1', authority_owner_id: 'owner-1',
        execution_scope: 'owner-unit' },
      { ...common, id: 'native-1', name: 'Review agent', state: 'running', origin: 'native',
        parent_id: 'owner-1', execution_kind: 'native', execution_owner_id: 'owner-1',
        authority_owner_id: 'owner-1', execution_scope: 'owner-unit', native_state: 'running',
        native_generation: generation,
        native_capabilities: { direct_input: true, cooperative_cancel: true, context_usage: false,
          model_selection: false, compaction: false, file_root: false } },
    ] },
  };
}

function independentOwnerModelsFrame(seq: number): Frame {
  const ownerId = 'fallback-owner';
  return {
    v: 1, channel: 'control', seq, ts: 1_700_000_000_000 + seq, type: 'models',
    content_type: 'application/json', body: { models: [{
      id: ownerId, name: 'Independent owner', state: 'running', last_activity: 1_700_000_000_000,
      workspace_id: 'ws-a', workspace_label: 'repo', origin: 'operator',
      capabilities: { coordinator: false, can_spawn: false }, execution_kind: 'independent',
      execution_owner_id: ownerId, authority_owner_id: ownerId, execution_scope: 'owner-unit',
      native_capabilities: {
        direct_input: false, cooperative_cancel: false, context_usage: false,
        model_selection: false, compaction: false, file_root: false,
      },
    }] },
  };
}

function nestedOwnerAndNativeModelsFrame(seq: number): Frame {
  const common = {
    workspace_id: 'ws-a', workspace_label: 'repo', last_activity: 1_700_000_000_000 + seq,
    capabilities: { coordinator: false, can_spawn: false }, execution_scope: 'owner-unit',
    native_capabilities: {
      direct_input: false, cooperative_cancel: false, context_usage: false,
      model_selection: false, compaction: false, file_root: false,
    },
  };
  return {
    v: 1, channel: 'control', seq, ts: 1_700_000_000_000 + seq, type: 'models',
    content_type: 'application/json', body: { models: [
      { ...common, id: 'owner-1', name: 'Root resident', state: 'running', origin: 'operator',
        execution_kind: 'independent', execution_owner_id: 'owner-1', authority_owner_id: 'owner-1' },
      { ...common, id: 'spawned-owner', name: 'Spawned independent owner', state: 'running',
        origin: 'tunel-spawned', parent_id: 'owner-1', execution_kind: 'independent',
        execution_owner_id: 'spawned-owner', authority_owner_id: 'spawned-owner' },
      { ...common, id: 'native-grandchild', name: 'Native grandchild', state: 'running',
        origin: 'native', parent_id: 'spawned-owner', execution_kind: 'native',
        execution_owner_id: 'spawned-owner', authority_owner_id: 'spawned-owner',
        native_state: 'running', native_generation: 4,
        native_capabilities: { ...common.native_capabilities, direct_input: true } },
    ] },
  };
}

function chatAck(modelId: string, nonce: string, delivered: boolean, reason: string | null): Frame {
  return {
    v: 1, channel: 'control', model_id: modelId, seq: 2, ts: 1_700_000_000_001, type: 'chat_ack',
    content_type: 'application/json', body: { model_id: modelId, nonce, delivered, reason },
  };
}

// Advance only the scheduled render. Running all timers would expire the receipt
// deadline before the acknowledgement arrives.
function deliver(cache: TraceCache, frame: Frame): void {
  cache.append(frame);
  mocks.onCb!({ kind: 'frame', frame });
  vi.advanceTimersToNextFrame();
}

/** Deliver a history event directly to test the gap catch-up path without a real
 * reconnect.
 */
function deliverAsCatchUp(cache: TraceCache, frame: Frame): void {
  mocks.onCb!({ kind: 'history', channel: frame.channel, frames: [frame] });
  vi.advanceTimersToNextFrame();
}

/** Both views receive the same handlers. Read the workspace render, which occurs first.
 */
function handlers(): Handlers {
  const call = mocks.renderWorkspaces.mock.calls.at(-1);
  if (!call) throw new Error('the workspace landing never rendered');
  return call[2] as Handlers;
}

function sessionState(): SessionState {
  const call = mocks.renderSession.mock.calls.at(-1);
  if (!call) throw new Error('the session screen never rendered');
  return call[2] as SessionState;
}

function nthSent(i: number): { modelId: string; text: string; nonce: string; nativeGeneration?: number } {
  const sent = mocks.sentChat[i];
  if (!sent) throw new Error(`only ${mocks.sentChat.length} chat(s) sent so far, asked for #${i}`);
  return sent;
}

async function openOnModel(id: string): Promise<{ h: Handlers; cache: TraceCache }> {
  vi.useRealTimers(); // fake-indexeddb completes its startup read on a real task
  const { run, initialStartup } = await import('../src/app.js');
  await initialStartup;
  vi.useFakeTimers();
  const root = document.createElement('div');
  const keys = generateDeviceKeys();
  const cache = new TraceCache(512);
  const state = { serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://10.7.0.1/ws' };
  opened(await run(state, keys, cache, root));
  deliver(cache, modelsFrame([{ id, state: 'running', last_activity: 1_700_000_000_000 }]));
  const h = handlers();
  h.onOpenModel(id);
  return { h, cache };
}

test('the app binds the composer tap once and routes direct dictation results to its controller', async () => {
  const { h } = await openOnModel('m1');
  const shell = document.createElement('section');
  const input = document.createElement('textarea');
  const button = document.createElement('button');
  const status = document.createElement('div');
  const target = { kind: 'composer' as const, shell, input, button, status };
  const event = new Event('pointerdown') as PointerEvent;
  h.onDictationTap?.('m1', target, event);
  expect(mocks.dictationPointers).toEqual([['m1', target, event]]);

  const partial: ConnEvent = {
    kind: 'dictation-partial', modelId: 'm1', requestId: 'request-1', revision: 1,
    text: 'private transcript', audioThroughMs: 300,
  };
  mocks.onCb!(partial);
  expect(mocks.dictationAccepted).toContain(partial);
  // Dictation transcripts stay outside durable app state and the session renderer's
  // input.
  expect(JSON.stringify(sessionState())).not.toContain('private transcript');
});

test('the app passes Workspaces for every session opened from the landing', async () => {
  const { h } = await openOnModel('direct');
  expect(sessionState().backTarget).toBe('workspaces');

  h.onBack();
  h.onOpenModel('inline');
  expect(sessionState().backTarget).toBe('workspaces');
});

test('a chat_ack with delivered:false marks the message the device just sent', async () => {
  const { h, cache } = await openOnModel('m1');
  h.onSend('m1', 'are you there?');
  const sent = nthSent(0);
  expect(sent).toMatchObject({ modelId: 'm1', text: 'are you there?' });
  expect(sessionState().chat).toBeNull();

  deliver(cache, chatAck('m1', sent.nonce, false, 'resident m1 is not connected'));
  expect(sessionState().chat).toEqual({
    text: 'are you there?',
    reason: 'resident m1 is not connected',
    nonce: sent.nonce,
  });
});

// Use a valid outstanding nonce with no `model_id` so this tests the acknowledgement
// validator rather than a failed nonce lookup.
test('a chat_ack with no model_id is ignored, and the send is still genuinely outstanding', async () => {
  const { h, cache } = await openOnModel('m1');
  h.onSend('m1', 'are you there?');
  const sent = nthSent(0);
  expect(sessionState().chat).toBeNull();

  deliver(cache, {
    v: 1, channel: 'control', seq: 2, ts: 1_700_000_000_001, type: 'chat_ack',
    content_type: 'application/json',
    body: { nonce: sent.nonce, delivered: false, reason: 'resident m1 is not connected' },
  });
  expect(sessionState().chat).toBeNull();

  // A valid later receipt must still apply, proving the invalid receipt did not consume
  // the outstanding send.
  deliver(cache, chatAck('m1', sent.nonce, false, 'resident m1 is not connected'));
  expect(sessionState().chat).toEqual({
    text: 'are you there?',
    reason: 'resident m1 is not connected',
    nonce: sent.nonce,
  });
});

// Successful receipts clear earlier delivery failures. The resident's reply appears
// separately in the trace.
test('a chat_ack with delivered:true clears an earlier mark', async () => {
  const { h, cache } = await openOnModel('m1');
  h.onSend('m1', 'first try');
  deliver(cache, chatAck('m1', nthSent(0).nonce, false, 'resident m1 is not connected'));
  expect(sessionState().chat).not.toBeNull();

  h.onSend('m1', 'second try');
  deliver(cache, chatAck('m1', nthSent(1).nonce, true, null));
  expect(sessionState().chat).toBeNull();
});

test('native app projection uses the exact generation and owner, and fences stale or duplicate cancellation', async () => {
  vi.useRealTimers();
  const { run, initialStartup } = await import('../src/app.js');
  await initialStartup;
  vi.useFakeTimers();
  const root = document.createElement('div');
  const keys = generateDeviceKeys();
  const cache = new TraceCache(512);
  opened(await run({ serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://10.7.0.1/ws' }, keys, cache, root));

  deliver(cache, ownerAndNativeModelsFrame(7, 1));
  const h = handlers();
  h.onOpenModel('native-1');
  expect(sessionState().native).toMatchObject({
    nativeGeneration: 7,
    cooperativeCancelMeasured: true,
    controls: { directInput: true, cancellation: 'enabled' },
    owner: { id: 'owner-1', name: 'Coordinator', scope: 'owner-unit' },
  });

  h.onCancelNative?.('native-1', 6);
  expect(mocks.sentNativeCancels).toEqual([]);
  h.onCancelNative?.('native-1', 7);
  expect(mocks.sentNativeCancels).toEqual([{ modelId: 'native-1', generation: 7, nonce: 'nc1' }]);
  expect(sessionState().native?.cancellation).toMatchObject({ nativeGeneration: 7, state: 'pending' });
  h.onCancelNative?.('native-1', 7);
  expect(mocks.sentNativeCancels).toHaveLength(1);

  deliver(cache, ownerAndNativeModelsFrame(8, 2));
  h.onCancelNative?.('native-1', 7);
  expect(mocks.sentNativeCancels).toHaveLength(1);
  expect(sessionState().native?.nativeGeneration).toBe(8);
});

test('native chat passes the rendered generation and independent chat omits it', async () => {
  vi.useRealTimers();
  const { run, initialStartup } = await import('../src/app.js');
  await initialStartup;
  vi.useFakeTimers();
  const root = document.createElement('div');
  const keys = generateDeviceKeys();
  const cache = new TraceCache(512);
  opened(await run({ serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://10.7.0.1/ws' }, keys, cache, root));

  deliver(cache, ownerAndNativeModelsFrame(7, 1));
  let h = handlers();
  h.onOpenModel('native-1');
  h.onSend('native-1', 'native words', sessionState().native?.nativeGeneration);
  expect(mocks.sentChat[0]).toMatchObject({
    modelId: 'native-1', text: 'native words', nativeGeneration: 7,
  });

  const independent = await openOnModel('independent-1');
  h = independent.h;
  h.onSend('independent-1', 'ordinary words');
  expect(mocks.sentChat[1]).toMatchObject({ modelId: 'independent-1', text: 'ordinary words' });
  expect(mocks.sentChat[1]).not.toHaveProperty('nativeGeneration');
});

test('an independent owner with only fallback activity can open and load its Spawned pane', async () => {
  vi.useRealTimers();
  const { run, initialStartup } = await import('../src/app.js');
  await initialStartup;
  vi.useFakeTimers();
  const root = document.createElement('div');
  const keys = generateDeviceKeys();
  const cache = new TraceCache(512);
  opened(await run({ serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://10.7.0.1/ws' }, keys, cache, root));

  deliver(cache, independentOwnerModelsFrame(1));
  handlers().onOpenModel('fallback-owner');
  expect(sessionState().spawnedPaneAvailable).toBe(true);

  mocks.subscriptions = [];
  handlers().onOpenSpawnedPane?.('fallback-owner');
  expect(mocks.subscriptions).toEqual([{
    channel: 'native-unattributed/fallback-owner', mode: 'from-zero',
  }]);

  deliver(cache, {
    v: 1, channel: 'native-unattributed/fallback-owner', seq: 1, ts: 1_700_000_000_010,
    type: 'native_unattributed', content_type: 'application/json',
    body: { event_id: 'fallback-only', raw: { type: 'assistant', text: 'unattributed work' }, folds_fallback: false },
  });
  expect(sessionState().pane).toBe('spawned');
  expect(sessionState().spawnedPane?.unidentified).toBe(true);

  // Open unidentified activity read-only and return Back to the owner's Spawned pane.
  mocks.subscriptions = [];
  handlers().onOpenSpawnedChild?.('fallback-owner', 'unidentified:fallback-owner');
  expect(mocks.subscriptions).toEqual([{
    channel: 'native-unattributed/fallback-owner', mode: 'from-zero',
  }]);
  expect(sessionState().title).toBe('Unidentified sub-agent');
  expect(sessionState().native?.controls.directInput).toBe(false);
  expect(sessionState().frames.map((frame) => frame.seq)).toEqual([1]);
  expect(sessionState().backTarget).toBe('spawned');
});

test('a native grandchild uses its spawned independent execution owner for hard Stop', async () => {
  vi.useRealTimers();
  const { run, initialStartup } = await import('../src/app.js');
  await initialStartup;
  vi.useFakeTimers();
  const root = document.createElement('div');
  const keys = generateDeviceKeys();
  const cache = new TraceCache(512);
  opened(await run({ serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://10.7.0.1/ws' }, keys, cache, root));

  deliver(cache, nestedOwnerAndNativeModelsFrame(1));
  const h = handlers();
  h.onOpenModel('native-grandchild');
  expect(sessionState().native?.owner).toEqual({
    id: 'spawned-owner', name: 'Spawned independent owner', scope: 'owner-unit',
  });
  h.onStop('spawned-owner');
  expect(mocks.sentStops).toEqual(['spawned-owner']);
});

test('asking the parent to relay opens the owner with a message to that sub-agent already typed', async () => {
  vi.useRealTimers();
  const { run, initialStartup, relayDraft } = await import('../src/app.js');
  await initialStartup;
  vi.useFakeTimers();
  const root = document.createElement('div');
  const keys = generateDeviceKeys();
  const cache = new TraceCache(512);
  opened(await run({ serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://10.7.0.1/ws' }, keys, cache, root));

  deliver(cache, nestedOwnerAndNativeModelsFrame(1));
  const h = handlers();
  h.onDraftChanged('spawned-owner', 'half-typed');
  h.onOpenModel('native-grandchild');
  h.onAskParentRelay?.('spawned-owner', 'native-grandchild');
  expect(sessionState().draft).toMatch(/this message: half-typed$/);
  expect(sessionState().native).toBeUndefined();
  expect(sessionState().draft).toMatch(/^Use (SendMessage|send_message) to send your sub-agent ".+" this message: /);
  expect(relayDraft({ harness: 'codex', native_task_label: 'sib_a', name: 'Turing' }))
    .toBe('Use send_message to send your sub-agent "sib_a" this message: ');
  expect(relayDraft({ name: 'review' })).toBe('Use SendMessage to send your sub-agent "review" this message: ');
});

test('ask_parent_relay_and_cancel_native_find_a_fetched_row', async () => {
  vi.useRealTimers();
  const { run, initialStartup } = await import('../src/app.js');
  await initialStartup;
  vi.useFakeTimers();
  const root = document.createElement('div');
  const keys = generateDeviceKeys();
  const cache = new TraceCache(512);
  opened(await run({ serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId,
    wsUrl: 'wss://10.7.0.1/ws' }, keys, cache, root));

  const frame = ownerAndNativeModelsFrame(7, 1);
  const models = (frame.body as { models: ActivityRow[] }).models;
  const fetched = models[1];
  if (!fetched) throw new Error('native fixture row is missing');
  deliver(cache, { ...frame, body: { models: [models[0]] } });
  mocks.onCb!({ kind: 'finished-children-started', nonce: 'fetched-1', request: {
    kind: 'ids', topId: 'owner-1', ids: ['native-1'],
  } });
  mocks.onCb!({ kind: 'finished-children', answer: {
    nonce: 'fetched-1', finished_generation: '', entries: [{
      id: 'native-1', row: fetched,
    }],
  } });

  const h = handlers();
  h.onOpenModel('native-1');
  h.onCancelNative?.('native-1', 7);
  expect(mocks.sentNativeCancels).toEqual([
    { modelId: 'native-1', generation: 7, nonce: 'nc1' },
  ]);
  h.onAskParentRelay?.('owner-1', 'native-1');
  expect(sessionState().draft).toMatch(/^Use (SendMessage|send_message).+this message: /);
});

test('an owner-channel unverified source stays in owner trace, not the unidentified row', async () => {
  vi.useRealTimers();
  const { run, initialStartup } = await import('../src/app.js');
  await initialStartup;
  vi.useFakeTimers();
  const root = document.createElement('div');
  const keys = generateDeviceKeys();
  const cache = new TraceCache(512);
  opened(await run({ serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://10.7.0.1/ws' }, keys, cache, root));

  deliver(cache, ownerAndNativeModelsFrame(7, 1));
  deliver(cache, {
    v: 1, channel: 'trace/owner-1', seq: 1, ts: 1_700_000_000_010,
    type: 'native_source_unverified', content_type: 'application/json',
    body: {
      event_id: 'source-1', diagnostic: 'The source could not be attributed to one native child.',
      raw: { source: 'inspectable' },
    },
  });

  const h = handlers();
  h.onOpenModel('owner-1');
  expect(sessionState().frames.some((frame) => frame.type === 'native_source_unverified')).toBe(true);
  expect(sessionState().spawnedPaneAvailable).toBe(true);
  expect(sessionState().spawnedPane?.unidentified).toBe(false);
  h.onOpenSpawnedPane?.('owner-1');
  expect(sessionState().pane).toBe('spawned');
  expect(sessionState().spawnedPane?.unidentified).toBe(false);
  expect(sessionState().frames.some((frame) => frame.type === 'native_source_unverified')).toBe(true);
});

// Clear the previous send's failure while the newest send has no receipt, so the old
// failure is not attributed to the new message.
test('sending again clears a stale mark before the new ack arrives', async () => {
  const { h, cache } = await openOnModel('m1');
  h.onSend('m1', 'first try');
  deliver(cache, chatAck('m1', nthSent(0).nonce, false, 'resident m1 is not connected'));
  expect(sessionState().chat).not.toBeNull();

  h.onSend('m1', 'second try');
  expect(sessionState().chat).toBeNull();
});

// After a reconnect, gap catch-up can deliver a missed receipt as history. Ignoring
// that path would leave a delivery failure undisplayed even though the receipt was
// cached.
test('a chat_ack that arrives only through catch-up still marks the message', async () => {
  const { h, cache } = await openOnModel('m1');
  h.onSend('m1', 'are you there?');
  const sent = nthSent(0);
  expect(sessionState().chat).toBeNull();

  deliverAsCatchUp(cache, chatAck('m1', sent.nonce, false, 'resident m1 is not connected'));
  expect(sessionState().chat).toEqual({
    text: 'are you there?',
    reason: 'resident m1 is not connected',
    nonce: sent.nonce,
  });
});

// Display the latest send's outcome regardless of receipt arrival order. An older
// failure or success must not overwrite or clear it.
test('two sends in flight each get their own outcome, not each other\'s', async () => {
  const { h, cache } = await openOnModel('m1');
  h.onSend('m1', 'first try');
  const first = nthSent(0);
  h.onSend('m1', 'second try');
  const second = nthSent(1);
  expect(first.nonce).not.toBe(second.nonce);

  // The older receipt must not attribute its failure to the newer send.
  deliver(cache, chatAck('m1', first.nonce, false, 'resident m1 is not connected'));
  expect(sessionState().chat).toBeNull();

  deliver(cache, chatAck('m1', second.nonce, false, 'still not connected'));
  expect(sessionState().chat).toEqual({ text: 'second try', reason: 'still not connected', nonce: second.nonce });

  // A stale success must not clear the newer send's failure.
  deliver(cache, chatAck('m1', first.nonce, true, null));
  expect(sessionState().chat).toEqual({ text: 'second try', reason: 'still not connected', nonce: second.nonce });
});

// A send without a link must show the same undelivered status as a failed receipt and
// must not throw from the Send gesture. The status lets `restoreUndeliveredDraft`
// return the text to the composer.
test('a chat sent with no link is marked undelivered, in the sentence an undelivered ack uses', async () => {
  const { h, cache } = await openOnModel('m1');
  mocks.linkDown = true;
  expect(() => h.onSend('m1', 'are you there?')).not.toThrow();
  const status = sessionState().chat;
  expect(status).toMatchObject({ text: 'are you there?', reason: 'try again.' });
  expect(status!.nonce).not.toBe('');

  mocks.linkDown = false;
  h.onSend('m1', 'second');
  deliver(cache, chatAck('m1', nthSent(0).nonce, false, null));
  expect(sessionState().chat?.reason).toBe(status!.reason);
});

// A pending receipt for an older send must not overwrite feedback for a newer attempt
// that could not be sent.
test('an older send answered after a not-sent one leaves the not-sent line standing', async () => {
  const { h, cache } = await openOnModel('m1');
  h.onSend('m1', 'first');
  const first = nthSent(0);
  mocks.linkDown = true;
  h.onSend('m1', 'second');
  mocks.linkDown = false;
  deliver(cache, chatAck('m1', first.nonce, true, null));
  expect(sessionState().chat).toMatchObject({ text: 'second', reason: 'try again.' });
});

// A lost receipt must eventually produce unknown delivery status, rather than leave the
// screen suggesting the resident is still processing the message.
test('a message whose receipt never arrives stops waiting for it', async () => {
  const { h } = await openOnModel('m1');
  h.onSend('m1', 'are you there?');
  nthSent(0);
  expect(sessionState().chat).toBeNull();

  vi.advanceTimersByTime(CHAT_RECEIPT_TIMEOUT_MS);

  const forM1 = mocks.renderSession.mock.calls.filter((call) => call[1] === 'm1');
  const last = forM1.at(-1)?.[2] as SessionState | undefined;
  if (!last) throw new Error('the session screen for m1 never rendered');
  expect(last.chat).toMatchObject({ text: 'are you there?', reason: '', unknown: true });
  const row = chatFailureRow(last.chat!);
  expect(row.getAttribute('data-chat-status')).toBe('unknown');
  expect(row.textContent).toBe('Delivery unknown: "are you there?"');
  // Do not restore the text: the message may have arrived even though its receipt did
  // not.
  expect(last.draft ?? '').toBe('');
  const shell = document.createElement('div');
  shell.innerHTML = '<textarea data-chat></textarea>';
  restoreUndeliveredDraft(shell, last.chat);
  expect((shell.querySelector('[data-chat]') as HTMLTextAreaElement).value).toBe('');
  expect(mocks.sentChat).toHaveLength(1);
});

// A late failure receipt replaces unknown delivery status and restores the text as an
// on-time failure would.
test('a not-delivered receipt after the deadline draws the ordinary line and gives the words back', async () => {
  const { h, cache } = await openOnModel('m1');
  h.onSend('m1', 'are you there?');
  const sent = nthSent(0);
  vi.advanceTimersByTime(CHAT_RECEIPT_TIMEOUT_MS);
  const shell = document.createElement('div');
  shell.innerHTML = '<textarea data-chat></textarea>';
  restoreUndeliveredDraft(shell, sessionState().chat);

  deliver(cache, chatAck('m1', sent.nonce, false, 'resident m1 is not connected'));
  expect(sessionState().chat).toEqual({
    text: 'are you there?', reason: 'resident m1 is not connected', nonce: sent.nonce,
  });
  restoreUndeliveredDraft(shell, sessionState().chat);
  expect((shell.querySelector('[data-chat]') as HTMLTextAreaElement).value).toBe('are you there?');
});

// @vitest-environment jsdom
// View tests alone cannot detect a disconnected handler. Each mock send
// returns a distinct nonce so correlation is exercised.

import { test, expect, vi, beforeEach, afterEach } from 'vitest';
import { stopsAppsAfterEach } from './helpers/stop-apps.js';
import 'fake-indexeddb/auto';
import type { ConnEvent } from '../src/connection/conn.js';
import { generateDeviceKeys } from '../src/identity.js';
import { TraceCache } from '../src/cache.js';
import type { Frame } from '../src/wire.js';
import { modelsFrame } from './helpers/app-frames.js';
import type { ApprovalDecision, Handlers } from '../src/views/types.js';
import type { SessionState } from '../src/views/session.js';
import type { ActionName } from '../src/diagnostics/schema.js';

document.body.innerHTML = '<div id="app"></div>';

const mocks = vi.hoisted(() => ({
  onCb: undefined as ((e: ConnEvent) => void) | undefined,
  renderWorkspaces: vi.fn(),
  renderSession: vi.fn(),
  sent: [] as { modelId: string; requestId: string; decision: ApprovalDecision; nonce: string }[],
  nonceCounter: 0,
  noted: [] as string[],
}));

vi.mock('../src/connection/conn.js', () => ({
  Conn: class {
    on(cb: (e: ConnEvent) => void): void { mocks.onCb = cb; }
    resume(): Promise<void> { return Promise.resolve(); }
    subscribe(): void {}
    setPushSubscription(): void {}
    sendChat(): string { return ''; }
    sendStop(): string { return ''; }
    sendResume(): string { return ''; }
    sendBrowse(): void {}
    sendLaunch(): string { return ''; }
    sendForget(): string { return ''; }
    hasPendingForget(): boolean { return false; }
    sendNotify(): void {}
    sendApproval(modelId: string, requestId: string, decision: ApprovalDecision): string {
      const nonce = `n${++mocks.nonceCounter}`;
      mocks.sent.push({ modelId, requestId, decision, nonce });
      return nonce;
    }
    historyBounds(): undefined { return undefined; }
    dispose(): void {}
  },
}));

// Record each diagnostics note's name, keeping the real hook behind it.
vi.mock('../src/diagnostics/sources.js', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../src/diagnostics/sources.js')>();
  return {
    ...actual,
    noteDiagnosticAction: (doc: Document, name: ActionName) => {
      mocks.noted.push(name);
      actual.noteDiagnosticAction(doc, name);
    },
  };
});

vi.mock('../src/views/workspaces.js', () => ({ renderWorkspaces: mocks.renderWorkspaces }));
vi.mock('../src/views/session.js', () => ({ renderSession: mocks.renderSession }));

beforeEach(() => {
  mocks.onCb = undefined;
  mocks.sent = [];
  mocks.noted = [];
  mocks.nonceCounter = 0;
  mocks.renderWorkspaces.mockClear();
  mocks.renderSession.mockClear();
  vi.useFakeTimers();
});

afterEach(() => { vi.useRealTimers(); });

const opened = stopsAppsAfterEach();

function deliver(cache: TraceCache, frame: Frame): void {
  cache.append(frame);
  mocks.onCb!({ kind: 'frame', frame });
  vi.runAllTimers();
}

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

test('a tap on a card sends that decision for that request', async () => {
  const { h } = await openOnModel('m1');
  const offer = { type: 'addRules', rules: [{ toolName: 'Bash', ruleContent: 'echo:*' }] };
  h.onApproval('m1', 'r1', { decision: 'allow', suggestion: offer });
  expect(mocks.sent).toHaveLength(1);
  expect(mocks.sent[0]).toMatchObject({ modelId: 'm1', requestId: 'r1' });
  // Preserve the offered suggestion object through the app handler. The server accepts
  // only a suggestion equal to a harness offer, so reconstructing it incorrectly could
  // allow once without adding the rule.
  expect(mocks.sent[0]!.decision.suggestion).toBe(offer);
});

// Mutation: the approval handler without its note's name.
test('an answered card names the approval handler, and a decline records nothing', async () => {
  const { h } = await openOnModel('m1');
  h.onApproval('m1', 'r1', { decision: 'decline' });
  expect(mocks.noted, 'a decline is not instrumented').toEqual([]);
  h.onApproval('m1', 'r2', { decision: 'allow' });
  expect(mocks.noted).toEqual(['approval']);
});

test('the card shows a decision in flight, and then what the server answered', async () => {
  const { h } = await openOnModel('m1');
  h.onApproval('m1', 'r1', { decision: 'allow' });
  // The card takes pending state from the connection event rather than predicting it in
  // the handler.
  mocks.onCb!({ kind: 'approval', modelId: 'm1', requestId: 'r1', nonce: 'n1', state: 'pending' });
  expect(sessionState().approvals?.get('r1')).toEqual({ requestId: 'r1', nonce: 'n1', state: 'pending' });

  mocks.onCb!({
    kind: 'approval', modelId: 'm1', requestId: 'r1', nonce: 'n1',
    state: 'acknowledged', result: 'undelivered',
  });
  expect(sessionState().approvals?.get('r1')).toEqual({
    requestId: 'r1', nonce: 'n1', state: 'acknowledged', result: 'undelivered',
  });
});

// Several requests can block one session. Applying an outcome to another card would
// remove buttons from an unanswered request.
test('two cards on one session keep their own outcomes', async () => {
  const { h } = await openOnModel('m1');
  h.onApproval('m1', 'r1', { decision: 'allow' });
  h.onApproval('m1', 'r2', { decision: 'decline' });
  mocks.onCb!({
    kind: 'approval', modelId: 'm1', requestId: 'r1', nonce: 'n1', state: 'acknowledged', result: 'resolved',
  });
  mocks.onCb!({
    kind: 'approval', modelId: 'm1', requestId: 'r2', nonce: 'n2', state: 'acknowledged', result: 'stale',
  });
  const held = sessionState().approvals!;
  expect(held.get('r1')?.result).toBe('resolved');
  expect(held.get('r2')?.result).toBe('stale');
});

// Incoming activity updates rerender the session. Keeping outcomes only in card DOM
// would lose them on that redraw.
test('an outcome survives the frames that arrive after it', async () => {
  const { h, cache } = await openOnModel('m1');
  h.onApproval('m1', 'r1', { decision: 'allow' });
  mocks.onCb!({
    kind: 'approval', modelId: 'm1', requestId: 'r1', nonce: 'n1', state: 'acknowledged', result: 'undelivered',
  });
  deliver(cache, modelsFrame([{ id: 'm1', state: 'running', last_activity: 1_700_000_000_002 }]));
  expect(sessionState().approvals?.get('r1')?.result).toBe('undelivered');
});

// @vitest-environment jsdom
//
// The other half of the card: that the app actually sends what the operator
// tapped, and puts what the server answered back onto the card that asked.
// `test/views/approval.test.ts` checks the card calls its handler; nothing
// there can tell whether the handler is connected to anything, which is the
// exact shape of the inert controls this repository has already shipped.
//
// `Conn` is mocked so the ack can be driven directly with no transport or
// crypto in the way, and the views are mocked so the state the app hands the
// session screen can be read off the call. The mock's `sendApproval` mints a
// nonce and records the decision, the same as the real `Conn` does, because
// an ack that cannot be correlated proves nothing.
import { test, expect, vi, beforeEach, afterEach } from 'vitest';
import { stopsAppsAfterEach } from './helpers/stop-apps.js';
import 'fake-indexeddb/auto';
import type { ConnEvent } from '../src/conn.js';
import { generateDeviceKeys } from '../src/identity.js';
import { TraceCache } from '../src/cache.js';
import type { Frame } from '../src/wire.js';
import { modelsFrame } from './helpers/app-frames.js';
import type { ApprovalDecision, Handlers } from '../src/views/types.js';
import type { SessionState } from '../src/views/session.js';

document.body.innerHTML = '<div id="app"></div>';

const mocks = vi.hoisted(() => ({
  onCb: undefined as ((e: ConnEvent) => void) | undefined,
  renderWorkspaces: vi.fn(),
  renderSession: vi.fn(),
  sent: [] as { modelId: string; requestId: string; decision: ApprovalDecision; nonce: string }[],
  nonceCounter: 0,
}));

vi.mock('../src/conn.js', () => ({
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
    expandGap(): void {}
    dispose(): void {}
  },
}));

vi.mock('../src/views/workspaces.js', () => ({ renderWorkspaces: mocks.renderWorkspaces }));
vi.mock('../src/views/session.js', () => ({ renderSession: mocks.renderSession }));

beforeEach(() => {
  mocks.onCb = undefined;
  mocks.sent = [];
  mocks.nonceCounter = 0;
  mocks.renderWorkspaces.mockClear();
  mocks.renderSession.mockClear();
  vi.useFakeTimers();
});

afterEach(() => { vi.useRealTimers(); });

// Every app a test opens is stopped after it (see the helper).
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
  // By identity, not by shape: the control plane forwards only an offer equal
  // to one the harness itself made, so a copy made anywhere along this path
  // silently becomes an allow with no rule.
  expect(mocks.sent[0]!.decision.suggestion).toBe(offer);
});

test('the card shows a decision in flight, and then what the server answered', async () => {
  const { h } = await openOnModel('m1');
  h.onApproval('m1', 'r1', { decision: 'allow' });
  // Nothing is recorded optimistically: the state on the card is whatever the
  // connection has reported, and it reports `pending` itself.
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

// One session can be blocked on several requests at once, and each answer
// belongs to the card that asked. An outcome landing on the wrong card would
// take the buttons off a request nobody has answered.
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

// The trace tail is rebuilt on every incoming frame, so an outcome held on the
// card's own DOM would be gone by the next heartbeat-adjacent frame. This is
// the property that keeps it on the screen.
test('an outcome survives the frames that arrive after it', async () => {
  const { h, cache } = await openOnModel('m1');
  h.onApproval('m1', 'r1', { decision: 'allow' });
  mocks.onCb!({
    kind: 'approval', modelId: 'm1', requestId: 'r1', nonce: 'n1', state: 'acknowledged', result: 'undelivered',
  });
  deliver(cache, modelsFrame([{ id: 'm1', state: 'running', last_activity: 1_700_000_000_002 }]));
  expect(sessionState().approvals?.get('r1')?.result).toBe('undelivered');
});

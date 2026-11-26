// @vitest-environment jsdom
// Exercise removal through `run()` handlers and inspect the rendered `ListView`.
// Closing confirmation on send would hide a later refusal while leaving the resident
// listed. Mock connection events to verify confirmation remains available until the
// outcome is known.
import { test, expect, vi, beforeEach } from 'vitest';
import { stopsAppsAfterEach } from './helpers/stop-apps.js';
import 'fake-indexeddb/auto';
import type { ConnEvent } from '../src/conn.js';
import { generateDeviceKeys } from '../src/identity.js';
import { TraceCache } from '../src/cache.js';
import { modelsFrame } from './helpers/app-frames.js';
import type { Handlers, ListView, ModelRow } from '../src/views/types.js';

const opened = stopsAppsAfterEach();

document.body.innerHTML = '<div id="app"></div>';

const mocks = vi.hoisted(() => ({
  onCb: undefined as ((e: ConnEvent) => void) | undefined,
  renderWorkspaces: vi.fn(),
  forgot: [] as string[],
  forgotMany: [] as string[][],
  launched: [] as string[],
  // Model an unanswered transport request independently of the confirmation's visible
  // state.
  pending: new Set<string>(),
}));

let appRoot: HTMLElement | null = null;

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
    sendLaunch(_path: string, _create: boolean, _harness: string, name: string): string {
      mocks.launched.push(name);
      return 'launch-1';
    }
    sendForget(modelId: string): string { mocks.forgot.push(modelId); return 'n1'; }
    sendFinishedChildrenIds(topId: string, ids: readonly string[]): string {
      const nonce = 'finished-ids';
      mocks.onCb!({ kind: 'finished-children-started', nonce,
        request: { kind: 'ids', topId, ids: [...ids] } });
      return nonce;
    }
    sendFinishedChildrenList(parentId: string, topId = parentId, after?: string): string {
      const nonce = 'finished-list';
      mocks.onCb!({ kind: 'finished-children-started', nonce,
        request: { kind: 'list', parentId, topId,
          ...(after !== undefined ? { after } : {}) } });
      return nonce;
    }
    // Emit pending before returning the nonce, matching the real connection. The model
    // records batch ids from this event to block duplicate sends.
    sendForgetMany(modelIds: string[]): string {
      mocks.forgotMany.push(modelIds);
      mocks.onCb!({ kind: 'forget-many', modelIds, nonce: 'bulk-1', state: 'pending' });
      return 'bulk-1';
    }
    hasPendingForget(modelId: string): boolean { return mocks.pending.has(modelId); }
    expandGap(): void {}
    dispose(): void {}
  },
}));

vi.mock('../src/views/workspaces.js', () => ({ renderWorkspaces: mocks.renderWorkspaces }));

beforeEach(() => {
  appRoot = null;
  mocks.onCb = undefined;
  mocks.forgot = [];
  mocks.forgotMany = [];
  mocks.launched = [];
  mocks.pending.clear();
  mocks.renderWorkspaces.mockClear();
});

function lastRender(): { h: Handlers; list: ListView } {
  const call = mocks.renderWorkspaces.mock.calls.at(-1);
  if (!call) throw new Error('the workspace landing never rendered');
  return { h: call[2] as Handlers, list: (call[3] as { list: ListView }).list };
}

async function openApp(): Promise<Handlers> {
  const { run, initialStartup } = await import('../src/app.js');
  await initialStartup;
  const root = document.createElement('div');
  appRoot = root;
  const keys = generateDeviceKeys();
  const state = { serverPubHex: 'ab'.repeat(32), deviceId: keys.deviceId, wsUrl: 'wss://10.7.0.1/ws' };
  opened(await run(state, keys, new TraceCache(512), root));
  return lastRender().h;
}

function askAbout(h: Handlers, modelId: string): void {
  h.onToggleEdit();
  h.onConfirmForget(modelId);
}

test('the ask is passed to the connection, and nothing is removed locally', async () => {
  const h = await openApp();
  askAbout(h, 'm1');
  h.onForget('m1');
  expect(mocks.forgot).toEqual(['m1']);
  // Only an activity-map update removes the row. Sending the request must not remove it
  // optimistically.
  expect(lastRender().list.confirming).toBe('m1');
});

test('a removal in flight is shown as in flight, on the sheet that asked', async () => {
  const h = await openApp();
  askAbout(h, 'm1');
  mocks.onCb!({ kind: 'forget', modelId: 'm1', nonce: 'n1', state: 'pending' });
  const { list } = lastRender();
  expect(list.confirming).toBe('m1');
  expect(list.forget).toEqual({ modelId: 'm1', state: 'pending', result: undefined, repeat: false, nonce: 'n1' });
});

test('a completed removal closes the confirmation and puts the armed mode away', async () => {
  const h = await openApp();
  askAbout(h, 'm1');
  mocks.onCb!({ kind: 'forget', modelId: 'm1', nonce: 'n1', state: 'acknowledged', result: 'forgotten' });
  const { list } = lastRender();
  expect(list.confirming).toBeNull();
  expect(list.editing).toBe(false);
  // Retain the removal outcome until the activity map removes the row, so the operator
  // can interpret a row that is still visible.
  expect(list.forget?.result).toBe('forgotten');
});

test('every other answer leaves the confirmation up, because that is where it is read', async () => {
  for (const answer of ['running', 'busy', 'failed', 'not-found'] as const) {
    mocks.renderWorkspaces.mockClear();
    const h = await openApp();
    askAbout(h, 'm1');
    mocks.onCb!({ kind: 'forget', modelId: 'm1', nonce: 'n1', state: 'acknowledged', result: answer });
    const { list } = lastRender();
    expect(list.confirming, answer).toBe('m1');
    expect(list.editing, answer).toBe(true);
    expect(list.forget?.result, answer).toBe(answer);
  }
});

test('a server that never answers leaves the confirmation up as well', async () => {
  const h = await openApp();
  askAbout(h, 'm1');
  mocks.onCb!({ kind: 'forget', modelId: 'm1', nonce: 'n1', state: 'unacknowledged' });
  const { list } = lastRender();
  expect(list.confirming).toBe('m1');
  expect(list.forget?.state).toBe('unacknowledged');
});

test('opening a confirmation drops whatever the last one was told', async () => {
  const h = await openApp();
  askAbout(h, 'm1');
  mocks.onCb!({ kind: 'forget', modelId: 'm1', nonce: 'n1', state: 'acknowledged', result: 'failed' });
  // A new confirmation must not display the previous session's refusal as its own
  // outcome.
  h.onConfirmForget('m2');
  const { list } = lastRender();
  expect(list.confirming).toBe('m2');
  expect(list.forget).toBeUndefined();
});

test('a second ask while the first is still out is not sent, and says why', async () => {
  const h = await openApp();
  askAbout(h, 'm1');
  h.onForget('m1');
  mocks.pending.add('m1');
  expect(mocks.forgot).toEqual(['m1']);

  // Closing confirmation clears visible feedback but leaves the request pending.
  // Reopening and removing again must not bypass the pending-request guard.
  h.onConfirmForget(null);
  h.onConfirmForget('m1');
  expect(lastRender().list.forget).toBeUndefined();

  h.onForget('m1');
  // A duplicate can receive `not-found` while the first removal succeeds, incorrectly
  // displaying success as a refusal.
  expect(mocks.forgot).toEqual(['m1']);
  expect(lastRender().list.forget).toEqual({ modelId: 'm1', state: 'pending' });
});

test('a not-found after this device asked twice is carried as a repeat', async () => {
  const h = await openApp();
  askAbout(h, 'm1');
  h.onForget('m1');
  mocks.onCb!({ kind: 'forget', modelId: 'm1', nonce: 'n1', state: 'unacknowledged' });
  expect(lastRender().list.forget?.repeat).toBe(false);

  // After timeout the pending guard permits retry. A subsequent `not-found` therefore
  // means removal completed, unlike `not-found` on the first attempt.
  h.onForget('m1');
  expect(mocks.forgot).toEqual(['m1', 'm1']);
  mocks.onCb!({ kind: 'forget', modelId: 'm1', nonce: 'n2', state: 'acknowledged', result: 'not-found' });
  const { list } = lastRender();
  expect(list.forget?.repeat).toBe(true);
  // Treat repeated `not-found` as completed removal and close confirmation and edit
  // mode.
  expect(list.confirming).toBeNull();
  expect(list.editing).toBe(false);
});

test('a first-ask not-found is still a refusal, and still leaves the sheet up', async () => {
  const h = await openApp();
  askAbout(h, 'm1');
  h.onForget('m1');
  mocks.onCb!({ kind: 'forget', modelId: 'm1', nonce: 'n1', state: 'acknowledged', result: 'not-found' });
  const { list } = lastRender();
  expect(list.forget?.repeat).toBe(false);
  expect(list.confirming).toBe('m1');
});

test('the activity map catching up is what retires a removal outcome', async () => {
  // Advance the scheduled frame render so the assertion reads state after the
  // activity-map update.
  vi.useFakeTimers();
  const h = await openApp();
  askAbout(h, 'm1');
  mocks.onCb!({ kind: 'forget', modelId: 'm1', nonce: 'n1', state: 'acknowledged', result: 'forgotten' });

  // Keep the outcome visible while the activity map still includes the row.
  mocks.onCb!({ kind: 'frame', frame: modelsFrame([{ id: 'm1', state: 'stopped', last_activity: 1, harness: 'claude-code' }]) });
  vi.runAllTimers();
  expect(lastRender().list.forget?.result).toBe('forgotten');

  mocks.onCb!({ kind: 'frame', frame: modelsFrame([]) });
  vi.runAllTimers();
  expect(lastRender().list.forget).toBeUndefined();
  vi.useRealTimers();
});

test('a successful direct-session removal is rendered before a same-burst row-removal snapshot', async () => {
  const h = await openApp();
  vi.useFakeTimers();
  const root = appRoot!;
  const row: ModelRow = {
    id: 'm1', name: 'eta', state: 'handed-off', last_activity: 1_700_000_000_000,
    harness: 'claude-code', dir: '/work/eta', execution_kind: 'independent',
  } as ModelRow;
  mocks.onCb!({ kind: 'frame', frame: modelsFrame([row]) });
  vi.runAllTimers();
  h.onOpenModel('m1');
  h.onConfirmForget('m1');
  h.onForget('m1');

  const seen: string[] = [];
  const readStatus = (): void => {
    const result = root.querySelector('[data-forget-result]')?.getAttribute('data-forget-result');
    if (result && !seen.includes(result)) seen.push(result);
  };
  const observer = new MutationObserver(readStatus);
  observer.observe(root, { subtree: true, childList: true, attributes: true });

  // The connection emits the forget outcome before its generic acknowledgement frame.
  // The app renders that outcome synchronously.
  mocks.onCb!({ kind: 'forget', modelId: 'm1', nonce: 'n1', state: 'acknowledged', result: 'forgotten' });
  expect(root.querySelector('[data-session-forget][data-forget-result="forgotten"]')).not.toBeNull();

  // A following models frame clears outcome state immediately but schedules its DOM
  // update. This order lets observers receive the synchronous success render before the
  // row disappears.
  mocks.onCb!({ kind: 'frame', frame: modelsFrame([]) });
  expect(root.querySelector('[data-session-forget][data-forget-result="forgotten"]')).not.toBeNull();
  await Promise.resolve(); // MutationObserver delivery precedes requestAnimationFrame.
  expect(seen).toContain('forgotten');

  vi.runAllTimers();
  expect(root.querySelector('[data-forget-result]')).toBeNull();
  observer.disconnect();
  vi.useRealTimers();
});

test('leaving the list retires the outcome, the way a launch notice is retired', async () => {
  for (const leave of ['model', 'browser'] as const) {
    mocks.renderWorkspaces.mockClear();
    const h = await openApp();
    askAbout(h, 'm1');
    mocks.onCb!({ kind: 'forget', modelId: 'm1', nonce: 'n1', state: 'acknowledged', result: 'failed' });
    expect(lastRender().list.forget?.result, leave).toBe('failed');

    if (leave === 'model') { h.onOpenModel('m2'); h.onBack(); } else { h.onOpenBrowser(); h.onCloseBrowser(); }
    expect(lastRender().list.forget, leave).toBeUndefined();
  }
});

test('leaving edit mode takes the sheet and the last answer with it', async () => {
  const h = await openApp();
  askAbout(h, 'm1');
  mocks.onCb!({ kind: 'forget', modelId: 'm1', nonce: 'n1', state: 'acknowledged', result: 'busy' });
  h.onToggleEdit();
  const { list } = lastRender();
  expect(list.editing).toBe(false);
  expect(list.confirming).toBeNull();
  expect(list.forget).toBeUndefined();
});

// Clear `editing` and `confirming` on link loss. The view's `editing && !linkLost`
// guard only hides the sheet temporarily. Without clearing app state, reconnect would
// reopen an armed irreversible removal without another user action.
test('a link drop clears an armed confirmation, so a returning link does not un-hide it', async () => {
  const h = await openApp();
  mocks.onCb!({ kind: 'status', state: 'live' });
  askAbout(h, 'm1');
  expect(lastRender().list.confirming).toBe('m1');
  expect(lastRender().list.editing).toBe(true);

  // Check model state as well as the hidden sheet. A render-only link guard would leave
  // the confirmation armed.
  mocks.onCb!({ kind: 'status', state: 'reconnecting' });
  expect(lastRender().list.confirming).toBeNull();
  expect(lastRender().list.editing).toBe(false);

  // Reconnect would redisplay the confirmation if link loss had only hidden its DOM.
  mocks.onCb!({ kind: 'status', state: 'live' });
  const { list } = lastRender();
  expect(list.confirming).toBeNull();
  expect(list.editing).toBe(false);
});

test('the heartbeat-lost path clears an armed confirmation the same way', async () => {
  const h = await openApp();
  mocks.onCb!({ kind: 'status', state: 'live' });
  askAbout(h, 'm1');
  expect(lastRender().list.confirming).toBe('m1');

  mocks.onCb!({ kind: 'heartbeat-lost' });
  mocks.onCb!({ kind: 'heartbeat-ok' });
  const { list } = lastRender();
  expect(list.confirming).toBeNull();
  expect(list.editing).toBe(false);
});

// Read `connState` from workspace options to verify the app dispatches heartbeat status
// to the view. Removal-disarming tests read only `ListView`, and view-only tests supply
// status themselves.
test('the heartbeat-lost word reaches the list, and heartbeat-ok restores it', async () => {
  await openApp();
  mocks.onCb!({ kind: 'status', state: 'live' });
  const connStateAt = (): string | undefined => mocks.renderWorkspaces.mock.calls.at(-1)?.[3]?.connState as string | undefined;
  expect(connStateAt()).toBe('live');

  mocks.onCb!({ kind: 'heartbeat-lost' });
  expect(connStateAt()).toBe('kill switch may be down');

  mocks.onCb!({ kind: 'heartbeat-ok' });
  expect(connStateAt()).toBe('live');
});

// Carry the request nonce into dismissal identity so dismissing one refusal cannot hide
// the next for that session.
test('a removal outcome carries the nonce of the ask it answers', async () => {
  const h = await openApp();
  askAbout(h, 'm1');
  mocks.onCb!({ kind: 'forget', modelId: 'm1', nonce: 'n7', state: 'acknowledged', result: 'running' });
  expect(lastRender().list.forget?.nonce).toBe('n7');
  mocks.onCb!({ kind: 'forget', modelId: 'm1', nonce: 'n8', state: 'acknowledged', result: 'running' });
  expect(lastRender().list.forget?.nonce).toBe('n8');
});

function stoppedRow(id: string): ModelRow {
  return {
    id, name: id, state: 'stopped', last_activity: 1, harness: 'claude-code', dir: `/srv/${id}`,
    workspace_id: `ws-${id}`, workspace_label: id, origin: 'operator',
    capabilities: { coordinator: false, can_spawn: false }, execution_kind: 'independent',
  } as ModelRow;
}

function lastBulk(): { active: boolean; request?: { nonce: string; state: string }; outcomes: ReadonlyMap<string, string> } {
  return (mocks.renderWorkspaces.mock.calls.at(-1)![3] as { bulkRemoval: ReturnType<typeof lastBulk> }).bulkRemoval;
}

test('confirming a removal leaves edit mode at once, and its answer is still collected', async () => {
  vi.useFakeTimers();
  const h = await openApp();
  mocks.onCb!({ kind: 'status', state: 'live' });
  mocks.onCb!({ kind: 'frame', frame: modelsFrame([stoppedRow('alpha'), stoppedRow('beta')]) });
  vi.runAllTimers();
  h.onBulkEdit!({ kind: 'all' });
  h.onBulkToggle!('alpha');
  h.onBulkToggle!('beta');
  h.onBulkConfirm!();
  h.onBulkSend!();
  vi.useRealTimers();

  expect(mocks.forgotMany).toEqual([['alpha', 'beta']]);
  expect(lastBulk().active).toBe(false);
  expect(lastBulk().request).toMatchObject({ nonce: 'bulk-1', state: 'pending' });

  mocks.onCb!({ kind: 'forget-many', modelIds: ['alpha', 'beta'], nonce: 'bulk-1', state: 'acknowledged',
    results: [{ model_id: 'alpha', result: 'forgotten' }, { model_id: 'beta', result: 'running' }] });
  expect(lastBulk().active).toBe(false);
  expect(lastBulk().request).toMatchObject({ nonce: 'bulk-1', state: 'acknowledged' });
  expect([...lastBulk().outcomes]).toEqual([['alpha', 'forgotten'], ['beta', 'running']]);
});

test('a removal nobody answers is still settled after edit mode has gone', async () => {
  vi.useFakeTimers();
  const h = await openApp();
  mocks.onCb!({ kind: 'status', state: 'live' });
  mocks.onCb!({ kind: 'frame', frame: modelsFrame([stoppedRow('alpha')]) });
  vi.runAllTimers();
  h.onBulkEdit!({ kind: 'all' });
  h.onBulkToggle!('alpha');
  h.onBulkConfirm!();
  h.onBulkSend!();
  vi.useRealTimers();
  mocks.onCb!({ kind: 'forget-many', modelIds: ['alpha'], nonce: 'bulk-1', state: 'unacknowledged' });
  expect(lastBulk().active).toBe(false);
  expect(lastBulk().request).toMatchObject({ nonce: 'bulk-1', state: 'unacknowledged' });
});

test('a Spawned pane removal of a selected child reaches its confirmation and is sent', async () => {
  const h = await openApp();
  vi.useFakeTimers();
  mocks.onCb!({ kind: 'status', state: 'live' });
  const child = { ...stoppedRow('child'), parent_id: 'parent', origin: 'spawned' } as ModelRow;
  mocks.onCb!({ kind: 'frame', frame: modelsFrame([stoppedRow('parent'), child]) });
  vi.runAllTimers();
  vi.useRealTimers();
  h.onBulkEdit!({ kind: 'children', parentId: 'parent' });
  h.onBulkToggle!('child');
  h.onBulkConfirm!();
  // Spawned-pane rows all have parents. Confirmation must not require a root row.
  expect(mocks.forgotMany).toEqual([]);
  h.onBulkSend!();
  expect(mocks.forgotMany).toEqual([['child']]);
});

test('a header removal still out is not sent again after its confirmation is closed and reopened', async () => {
  const h = await openApp();
  vi.useFakeTimers();
  mocks.onCb!({ kind: 'status', state: 'live' });
  const child = { ...stoppedRow('child'), parent_id: 'parent', origin: 'spawned' } as ModelRow;
  mocks.onCb!({ kind: 'frame', frame: modelsFrame([stoppedRow('parent'), child]) });
  vi.runAllTimers();
  vi.useRealTimers();
  askAbout(h, 'parent');
  h.onForget('parent');
  expect(mocks.forgotMany).toEqual([['child', 'parent']]);

  // Closing and reopening confirmation must not permit another send while the first
  // batch is pending.
  h.onConfirmForget(null);
  h.onConfirmForget('parent');
  h.onForget('parent');
  expect(mocks.forgotMany).toEqual([['child', 'parent']]);
  expect(mocks.forgot).toEqual([]);
  expect(lastRender().list.forget).toMatchObject({ modelId: 'parent', state: 'pending' });

  // The first batch's outcome still belongs to the reopened parent confirmation.
  mocks.onCb!({ kind: 'forget-many', modelIds: ['child', 'parent'], nonce: 'bulk-1',
    state: 'acknowledged', results: [{ model_id: 'child', result: 'forgotten' },
      { model_id: 'parent', result: 'busy' }] });
  expect(lastRender().list.confirming).toBe('parent');
  expect(lastRender().list.forget).toMatchObject({ modelId: 'parent', result: 'busy' });
});

/** Create a pending `bulk-1` removal of both `parent` and its spawned `child`.
 */
async function headerRemovalSent(): Promise<Handlers> {
  const h = await openApp();
  vi.useFakeTimers();
  mocks.onCb!({ kind: 'status', state: 'live' });
  const child = { ...stoppedRow('child'), parent_id: 'parent', origin: 'spawned' } as ModelRow;
  mocks.onCb!({ kind: 'frame', frame: modelsFrame([stoppedRow('parent'), child]) });
  vi.runAllTimers();
  vi.useRealTimers();
  askAbout(h, 'parent');
  h.onForget('parent');
  expect(mocks.forgotMany).toEqual([['child', 'parent']]);
  return h;
}

// Release pending ids when an outcome arrives so a refused removal can be retried from
// either the current or a reopened confirmation.
test('a header removal answered with a refusal can be sent again', async () => {
  const h = await headerRemovalSent();
  mocks.onCb!({ kind: 'forget-many', modelIds: ['child', 'parent'], nonce: 'bulk-1',
    state: 'acknowledged', results: [{ model_id: 'child', result: 'forgotten' },
      { model_id: 'parent', result: 'busy' }] });
  h.onConfirmForget(null);
  h.onConfirmForget('parent');
  h.onForget('parent');
  expect(mocks.forgotMany).toHaveLength(2);
  expect(mocks.forgotMany[1]).toContain('parent');
});

// The connection maps `request_refused` for forget-many to `unacknowledged`. See
// `conn-request-refused.test.ts`.
test('a header removal the server would not carry out can be sent again', async () => {
  const h = await headerRemovalSent();
  mocks.onCb!({ kind: 'forget-many', modelIds: ['child', 'parent'], nonce: 'bulk-1',
    state: 'unacknowledged' });
  h.onForget('parent');
  expect(mocks.forgotMany).toEqual([['child', 'parent'], ['child', 'parent']]);
});

test('a header removal that timed out across a dropped link can be sent again', async () => {
  const h = await headerRemovalSent();
  // Link loss clears tree traversal state, but the request ids remain pending until its
  // outcome.
  mocks.onCb!({ kind: 'status', state: 'reconnecting' });
  mocks.onCb!({ kind: 'status', state: 'live' });
  mocks.onCb!({ kind: 'forget-many', modelIds: ['child', 'parent'], nonce: 'bulk-1',
    state: 'unacknowledged' });
  h.onConfirmForget('parent');
  expect(lastRender().list.forget?.state).not.toBe('pending');
  h.onForget('parent');
  expect(mocks.forgotMany).toEqual([['child', 'parent'], ['child', 'parent']]);
});

test('a header removal still out does not reach into another resident\'s confirmation', async () => {
  const h = await openApp();
  vi.useFakeTimers();
  mocks.onCb!({ kind: 'status', state: 'live' });
  const parent = { ...stoppedRow('parent'), finished_children: 1, finished_generation: 'g1' } as ModelRow;
  mocks.onCb!({ kind: 'frame', frame: modelsFrame([parent, stoppedRow('solo')]) });
  vi.runAllTimers();
  vi.useRealTimers();
  askAbout(h, 'parent');
  const hidden = { ...stoppedRow('hidden'), parent_id: 'parent', origin: 'spawned',
    execution_kind: 'native', native_state: 'completed' } as ModelRow;
  mocks.onCb!({ kind: 'finished-children', answer: { nonce: 'finished-list',
    finished_generation: 'g1', rows: [hidden], total: 1 } as never });
  expect(lastRender().list.finishedRemovalCount).toBe(1);
  h.onForget('parent');
  expect(mocks.forgotMany).toEqual([['hidden', 'parent']]);

  h.onConfirmForget(null);
  h.onConfirmForget('solo');
  expect(lastRender().list.confirming).toBe('solo');
  expect(lastRender().list.finishedRemovalCount ?? 0).toBe(0);

  // Settle the first removal without replacing feedback in another resident's open
  // confirmation.
  mocks.onCb!({ kind: 'forget-many', modelIds: ['hidden', 'parent'], nonce: 'bulk-1',
    state: 'acknowledged', results: [{ model_id: 'hidden', result: 'forgotten' },
      { model_id: 'parent', result: 'forgotten' }] });
  const { list } = lastRender();
  expect(list.confirming).toBe('solo');
  expect(list.editing).toBe(true);
  expect(list.forget?.modelId).not.toBe('parent');

  // The activity-map confirmation completes only the first removal tree and must
  // preserve another resident's sheet.
  vi.useFakeTimers();
  mocks.onCb!({ kind: 'frame', frame: modelsFrame([stoppedRow('solo')]) });
  vi.runAllTimers();
  vi.useRealTimers();
  expect(lastRender().list.confirming).toBe('solo');
  expect(lastRender().list.editing).toBe(true);
});

test('an activity map leaves a single resident\'s open confirmation where it is', async () => {
  const h = await openApp();
  vi.useFakeTimers();
  mocks.onCb!({ kind: 'status', state: 'live' });
  mocks.onCb!({ kind: 'frame', frame: modelsFrame([stoppedRow('solo')]) });
  vi.runAllTimers();
  askAbout(h, 'solo');
  mocks.onCb!({ kind: 'frame', frame: modelsFrame([stoppedRow('solo'), stoppedRow('other')]) });
  vi.runAllTimers();
  vi.useRealTimers();
  expect(lastRender().list.confirming).toBe('solo');
});

function lastNotice(): unknown {
  return (mocks.renderWorkspaces.mock.calls.at(-1)![3] as { notice?: unknown }).notice;
}

test('a refused launch with no name typed is reported under the name it would have had', async () => {
  vi.useFakeTimers();
  const h = await openApp();
  mocks.onCb!({ kind: 'status', state: 'live' });
  mocks.onCb!({ kind: 'frame', frame: modelsFrame([stoppedRow('proj')]) });
  vi.runAllTimers();
  vi.useRealTimers();
  h.onLaunch('/srv/proj', false, 'claude-code', '', false);
  expect(mocks.launched).toEqual(['']);
  expect(lastNotice()).toBeUndefined();
  mocks.onCb!({ kind: 'launch', nonce: 'launch-1', state: 'acknowledged', result: 'refused',
    reason: 'folder missing' });
  expect(lastNotice()).toEqual({ text: 'proj 2 not started: folder missing', key: 'launch-1' });
});

test('a refused launch is reported under the name that was typed', async () => {
  const h = await openApp();
  h.onLaunch('/srv/proj', false, 'claude-code', '  reporter ', false);
  mocks.onCb!({ kind: 'launch', nonce: 'launch-1', state: 'acknowledged', result: 'refused',
    reason: 'name already in use' });
  expect(lastNotice()).toEqual({ text: 'reporter not started: name already in use', key: 'launch-1' });
});

test('a started launch draws no line on the landing', async () => {
  const h = await openApp();
  h.onLaunch('/srv/proj', false, 'claude-code', 'reporter', false);
  mocks.onCb!({ kind: 'launch', nonce: 'launch-1', state: 'acknowledged', result: 'started', modelId: 'm9' });
  expect(lastNotice()).toBeUndefined();
});

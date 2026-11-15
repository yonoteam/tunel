// @vitest-environment jsdom
//
// What the list does between asking for a session to be removed and hearing
// back — driven through run()'s own dispatcher and its own handlers, not a
// copy of them.
//
// The view's tests can only be handed a ListView and asked what they draw
// from it. Which ListView the app arrives at is the other half, and it is the
// half that decides whether a refusal is ever seen: a sheet closed on the tap
// rather than on the answer takes the answer with it, and the user is left
// looking at a list that still has the session in it and nothing saying why.
//
// `Conn` is mocked so forget events can be driven directly, with no transport
// or crypto in the way; `renderWorkspaces` is mocked so the ListView the app
// hands it can be read off the call.
import { test, expect, vi, beforeEach } from 'vitest';
import { stopsAppsAfterEach } from './helpers/stop-apps.js';
import 'fake-indexeddb/auto';
import type { ConnEvent } from '../src/conn.js';
import { generateDeviceKeys } from '../src/identity.js';
import { TraceCache } from '../src/cache.js';
import { modelsFrame } from './helpers/app-frames.js';
import type { Handlers, ListView, ModelRow } from '../src/views/types.js';

// Every app a test opens is stopped after it (see the helper).
const opened = stopsAppsAfterEach();

document.body.innerHTML = '<div id="app"></div>';

const mocks = vi.hoisted(() => ({
  onCb: undefined as ((e: ConnEvent) => void) | undefined,
  renderWorkspaces: vi.fn(),
  forgot: [] as string[],
  forgotMany: [] as string[][],
  launched: [] as string[],
  // What the real connection knows and the app cannot: an ask that is out on
  // the wire and still unanswered.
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
    // Like the real connection, the pending event is emitted before the
    // nonce is returned. That event is all the app learns of a signed batch
    // still out: the model records its ids and guards a second send itself.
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

/** The arguments of the last list render: what the app decided to show. */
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

/** Arms the mode and asks about a session, the way two taps do. */
function askAbout(h: Handlers, modelId: string): void {
  h.onToggleEdit();
  h.onConfirmForget(modelId);
}

test('the ask is passed to the connection, and nothing is removed locally', async () => {
  const h = await openApp();
  askAbout(h, 'm1');
  h.onForget('m1');
  expect(mocks.forgot).toEqual(['m1']);
  // The list is drawn from the activity map; the row leaves when the server
  // says it has, not when the tap happened.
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
  // Still carried: the row survives until the next activity map, and until
  // then this line is the only thing saying what happened to it.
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
  // A second session asked about while the first one's refusal is still on
  // screen must not inherit it — it would read as this one's answer.
  h.onConfirmForget('m2');
  const { list } = lastRender();
  expect(list.confirming).toBe('m2');
  expect(list.forget).toBeUndefined();
});

test('a second ask while the first is still out is not sent, and says why', async () => {
  const h = await openApp();
  askAbout(h, 'm1');
  h.onForget('m1');
  mocks.pending.add('m1'); // the connection now has an unanswered forget out
  expect(mocks.forgot).toEqual(['m1']);

  // Closing the sheet drops what this device was told, but not the ask. The
  // walk-around the in-flight guard cannot see: Keep it, reopen, Remove.
  h.onConfirmForget(null);
  h.onConfirmForget('m1');
  expect(lastRender().list.forget).toBeUndefined();

  h.onForget('m1');
  // Not sent — a duplicate is answered `not-found` by a daemon that is
  // hardened against exactly this race, which would show as a refusal for a
  // removal that is working.
  expect(mocks.forgot).toEqual(['m1']);
  // And not silently dropped either: the sheet goes back to saying what is
  // true, which is that it is still waiting.
  expect(lastRender().list.forget).toEqual({ modelId: 'm1', state: 'pending' });
});

test('a not-found after this device asked twice is carried as a repeat', async () => {
  const h = await openApp();
  askAbout(h, 'm1');
  h.onForget('m1');
  mocks.onCb!({ kind: 'forget', modelId: 'm1', nonce: 'n1', state: 'unacknowledged' });
  expect(lastRender().list.forget?.repeat).toBe(false);

  // The timeout cleared the connection's pending entry, so the retry really
  // is sent — this is the case the in-flight guard cannot cover, and the one
  // where the view has to read the answer differently.
  h.onForget('m1');
  expect(mocks.forgot).toEqual(['m1', 'm1']);
  mocks.onCb!({ kind: 'forget', modelId: 'm1', nonce: 'n2', state: 'acknowledged', result: 'not-found' });
  const { list } = lastRender();
  expect(list.forget?.repeat).toBe(true);
  // Read as gone, so the sheet is closed and the mode put away — the same as
  // a removal that was confirmed, because that is what it is.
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
  // An activity map is a `frame`, and frames render on a scheduled tick
  // rather than synchronously — so the render this reads has to be the one
  // after the map, not the one before it.
  vi.useFakeTimers();
  const h = await openApp();
  askAbout(h, 'm1');
  mocks.onCb!({ kind: 'forget', modelId: 'm1', nonce: 'n1', state: 'acknowledged', result: 'forgotten' });

  // Still shown while the row is still on the list: that gap is the whole
  // reason the line exists.
  mocks.onCb!({ kind: 'frame', frame: modelsFrame([{ id: 'm1', state: 'stopped', last_activity: 1, harness: 'claude-code' }]) });
  vi.runAllTimers();
  expect(lastRender().list.forget?.result).toBe('forgotten');

  // And retired the moment the list itself says what the line was saying.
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

  // `Conn.noteForgetAck` emits this event before its generic forget_ack frame;
  // app.ts handles the event and calls `rerender()` synchronously.
  mocks.onCb!({ kind: 'forget', modelId: 'm1', nonce: 'n1', state: 'acknowledged', result: 'forgotten' });
  expect(root.querySelector('[data-session-forget][data-forget-result="forgotten"]')).not.toBeNull();

  // The authoritative models frame retires the model outcome immediately,
  // while the DOM update remains coalesced until the scheduled frame flush.
  // This is the back-to-back order implicated by the walkthrough observer.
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

// the home view already hides the sheet at render time while the link is
// down (`editing && !linkLost`) — that part was never the bug. The bug is
// what happens underneath: `editing` and `confirming` are app state, not
// view state, and a render-time guard does nothing once the guard's own
// condition goes back to false. Left alone, a link that drops and returns
// hands back the exact confirmation sheet that was open when it dropped,
// with Remove still armed, and no tap of the user's behind it — the one
// modal in the app fronting an action that cannot be undone.
test('a link drop clears an armed confirmation, so a returning link does not un-hide it', async () => {
  const h = await openApp();
  mocks.onCb!({ kind: 'status', state: 'live' });
  askAbout(h, 'm1');
  expect(lastRender().list.confirming).toBe('m1');
  expect(lastRender().list.editing).toBe(true);

  // The drop: the sheet vanishes from the render (linkLost), but that alone
  // does not prove the state was cleared — the next assertion is the one
  // that would fail if only the render-time guard existed.
  mocks.onCb!({ kind: 'status', state: 'reconnecting' });
  expect(lastRender().list.confirming).toBeNull();
  expect(lastRender().list.editing).toBe(false);

  // The return: if the underlying state had survived the drop, it would
  // reappear right here.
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

// No `app-*.test.ts` or walkthrough story asserts the connection-state word
// itself: the heartbeat-lost/heartbeat-ok tests above only ever check the
// removal-disarm side effect, and the home view's `connState` is in options,
// not a field on the `ListView` object `lastRender`
// reads. `'kill switch may be down'` is otherwise only asserted in
// workspace-view tests, which hand the string in as an argument rather than
// proving `app.ts` produces it. This closes that gap, driven through `run()`'s
// real dispatcher rather than a hand-built `ListView`.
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

// A removal's red line is dismissed per ask: the nonce rides the outcome, so
// dismissing one refusal does not hide the next one for the same session.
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

/** The bulk state the last landing render was handed. */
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
  // Back on the landing as it normally is, with the request still out.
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
  // Every child on this pane has a parent; none is a tree root, so the
  // confirmation must not depend on finding one.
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

  // Keep it, reopen, Remove: the walk-around a fresh confirmation would allow.
  h.onConfirmForget(null);
  h.onConfirmForget('parent');
  h.onForget('parent');
  expect(mocks.forgotMany).toEqual([['child', 'parent']]);
  expect(mocks.forgot).toEqual([]);
  expect(lastRender().list.forget).toMatchObject({ modelId: 'parent', state: 'pending' });

  // The answer to the first ask is still read as this header's answer.
  mocks.onCb!({ kind: 'forget-many', modelIds: ['child', 'parent'], nonce: 'bulk-1',
    state: 'acknowledged', results: [{ model_id: 'child', result: 'forgotten' },
      { model_id: 'parent', result: 'busy' }] });
  expect(lastRender().list.confirming).toBe('parent');
  expect(lastRender().list.forget).toMatchObject({ modelId: 'parent', result: 'busy' });
});

/** A live list with `parent` and its spawned `child`, the header's tree
 *  removal for `parent` signed and pending as `bulk-1`. */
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

// Once a removal has its answer, the ids it held stop guarding: a removal the
// server refused can be asked for again, from the same sheet or a reopened one.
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

// The connection reports a `request_refused` for a forget-many as this same
// `unacknowledged` event (`conn-request-refused.test.ts`).
test('a header removal the server would not carry out can be sent again', async () => {
  const h = await headerRemovalSent();
  mocks.onCb!({ kind: 'forget-many', modelIds: ['child', 'parent'], nonce: 'bulk-1',
    state: 'unacknowledged' });
  h.onForget('parent');
  expect(mocks.forgotMany).toEqual([['child', 'parent'], ['child', 'parent']]);
});

test('a header removal that timed out across a dropped link can be sent again', async () => {
  const h = await headerRemovalSent();
  // The drop takes the walk with it; only the request's own ids are left.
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

  // Kept it while it is out, then asked about a different resident.
  h.onConfirmForget(null);
  h.onConfirmForget('solo');
  expect(lastRender().list.confirming).toBe('solo');
  expect(lastRender().list.finishedRemovalCount ?? 0).toBe(0);

  // The first removal still settles, but not on this sheet.
  mocks.onCb!({ kind: 'forget-many', modelIds: ['hidden', 'parent'], nonce: 'bulk-1',
    state: 'acknowledged', results: [{ model_id: 'hidden', result: 'forgotten' },
      { model_id: 'parent', result: 'forgotten' }] });
  const { list } = lastRender();
  expect(list.confirming).toBe('solo');
  expect(list.editing).toBe(true);
  expect(list.forget?.modelId).not.toBe('parent');

  // The map that confirms the first removal ends its kept tree, and only
  // that tree: the sheet open for another resident stays.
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

/** The launch notice the last landing render was handed. */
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

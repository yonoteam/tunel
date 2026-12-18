import { afterEach, describe, expect, it, vi } from 'vitest';
import { Conn, type ConnEvent, type Transport } from '../src/connection/conn.js';
import { TraceCache } from '../src/cache.js';
import { generateDeviceKeys, hex } from '../src/identity.js';
import { PROTO_V, type Frame } from '../src/wire.js';
import { x25519 } from '@vendor/@noble/curves/ed25519.js';
import { IKResponder } from './helpers/ik-responder.js';
import { PendingRequests } from '../src/connection/conn-correlate.js';
const at = (o: any, p: string): any => { const k = p.split('.'); const last = k.pop()!; const owner = k.reduce((v, key) => v[key], o); const value = owner[last]; return typeof value === 'function' ? value.bind(owner) : value; };

function fixture() {
  const transport: Transport = { send: () => {}, onBinary: () => {}, onText: () => {}, onClose: () => {}, close: () => {} };
  const conn = new Conn({ keys: generateDeviceKeys(), cache: new TraceCache(8), connect: () => transport });
  // Exercise private handlers with the direct-frame shape supplied by the dispatcher.
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  const inner = conn as any;
  inner.transport = transport;
  inner.session = { encrypt: (bytes: Uint8Array) => bytes };
  const events: ConnEvent[] = [];
  conn.on((event) => events.push(event));
  return { conn, inner, events, transport };
}

function frame(type: string, body: unknown, channel = 'control'): Frame {
  return { v: PROTO_V, channel, model_id: 'm1', seq: 0, ts: 1, type, content_type: 'application/json', body };
}

// Keep this ownership inventory as test data rather than runtime request policy.
const families = [
  { name: 'stop', map: 'lifecycle.pendingStops', noLink: 'not-sent', disposal: 'clears', send: (c: Conn) => c.sendStop('m1'), handler: 'lifecycle.noteStopAck', type: 'stop_ack' },
  { name: 'compact', map: 'pendingCompacts', noLink: 'throws', disposal: 'clears', send: (c: Conn) => c.sendCompact('m1'), handler: 'noteCompactAck', type: 'compact_ack' },
  { name: 'harness-model', map: 'pendingHarnessModels', noLink: 'throws', disposal: 'clears', send: (c: Conn) => c.sendSetHarnessModel('m1', 'sonnet'), handler: 'noteHarnessModelAck', type: 'harness_model_ack' },
  { name: 'revoke', map: 'pendingRevokes', noLink: 'null', disposal: 'clears', send: (c: Conn) => c.sendRevoke('d1'), handler: 'noteRevokeAck', type: 'revoke_ack' },
  { name: 'read', map: 'files.pendingReads', noLink: 'throws', disposal: 'clears', send: (c: Conn) => c.sendRead('m1', 'a') },
  { name: 'found', map: 'files.pendingFound', noLink: 'null', disposal: 'clears', send: (c: Conn) => c.askFoundTranscript('f1', undefined) },
  { name: 'launch-models', map: 'files.pendingLaunchModels', noLink: 'null', disposal: 'clears', send: (c: Conn) => c.askLaunchModels({ harness: 'claude-code' }) },
  { name: 'preview', map: 'files.pendingPreviews', noLink: 'throws', disposal: 'clears', send: (c: Conn) => c.sendPreview('m1', 'a') },
  { name: 'app', map: 'files.pendingApps', noLink: 'deadline', disposal: 'clears', send: (c: Conn) => c.sendOpenApp('m1', 'a', 'screen') },
  { name: 'launch', map: 'lifecycle.pendingLaunches', noLink: 'throws', disposal: 'clears', send: (c: Conn) => c.sendLaunch('', false, 'claude-code', '', false), handler: 'lifecycle.noteLaunchAck', type: 'launch_ack' },
  { name: 'resume', map: 'lifecycle.pendingResumes', noLink: 'not-sent', disposal: 'clears', send: (c: Conn) => c.sendResume('m1'), handler: 'lifecycle.noteResumeAck', type: 'resume_ack' },
  { name: 'forget', map: 'lifecycle.pendingForgets', noLink: 'empty', disposal: 'clears', send: (c: Conn) => c.sendForget('m1'), handler: 'lifecycle.noteForgetAck', type: 'forget_ack' },
  { name: 'forget-many', map: 'lifecycle.pendingForgetMany', noLink: 'empty', disposal: 'clears', send: (c: Conn) => c.sendForgetMany(['m1']), handler: 'lifecycle.noteForgetManyAck', type: 'forget_many_ack' },
  { name: 'native-cancel', map: 'lifecycle.pendingNativeCancels', noLink: 'throws', disposal: 'clears', send: (c: Conn) => c.sendCancelNative('m1', 1), handler: 'lifecycle.noteCancelNativeAck', type: 'cancel_native_ack' },
  { name: 'approval', map: 'lifecycle.pendingApprovals', noLink: 'throws', disposal: 'clears', send: (c: Conn) => c.sendApproval('m1', 'r1', { decision: 'allow' }), handler: 'lifecycle.noteApprovalAck', type: 'approval_ack' },
] as const;

// These owners require policies beyond the ordinary nonce/timer map. Heartbeat and
// reconnect timers belong to connection lifecycle rather than requests.
const specialized = [
  { name: 'usageTimer', noLink: 'null', disposal: 'clears', deadline: true },
  { name: 'deploy.rootResponseTimer', noLink: 'throws after arming decline', disposal: 'clears', deadline: true },
  { name: 'files.pendingBrowse', noLink: 'throws after insertion', disposal: 'retained', deadline: false },
  { name: 'deploy.pendingDeployEnrolls', noLink: 'throws after insertion', disposal: 'clears', deadline: false },
  { name: 'pendingDictations', noLink: 'throws', disposal: 'clears', deadline: false },
] as const;

afterEach(() => { vi.clearAllTimers(); vi.useRealTimers(); vi.restoreAllMocks(); });

it('registers every actual PendingRequests property exactly once for disposal', () => {
  const { conn } = fixture();
  const properties = conn as unknown as Record<string, unknown>;
  const owners = Object.values(properties).filter((value) => value instanceof PendingRequests);
  const registry = properties.requestLifetimeOwners as readonly PendingRequests<unknown, unknown>[];
  expect(owners.length).toBeGreaterThan(0);
  expect(registry).toHaveLength(owners.length);
  for (const owner of owners) expect(registry.filter((entry) => entry === owner)).toHaveLength(1);
  conn.dispose();
});

it('repeated disposal cancels every deadline without later events and closes both transports', async () => {
  vi.useFakeTimers();
  const { conn, inner, events, transport } = fixture();
  for (const row of families) row.send(conn);
  conn.sendRead('m1', 'a', 10);
  conn.sendUsageLimits();
  const command = { request_id: 'r1', argv: ['id'], cwd: '/' };
  inner.deploy.noteRootCard(frame('root_card', { ...command, requested_at: 1, expires_at: 2 }, 'update'));
  await conn.sendRootResponse(command, 'decline');
  conn.sendDictateBegin({ modelId: 'm1', requestId: 'r1', leftContext: '', rightContext: '' });
  conn.sendDeployEnroll('key');
  conn.noteHeartbeat();
  const close = vi.spyOn(transport, 'close');
  const pairingClose = vi.fn();
  inner.pairingTransport = { close: pairingClose };
  expect(vi.getTimerCount()).toBe(families.length + 3);
  const before = [...events];
  expect(inner.pendingDictations.size).toBe(1);
  expect(inner.deploy.pendingDeployEnrolls.size).toBe(1);
  conn.dispose();
  expect(close).toHaveBeenCalledOnce();
  expect(pairingClose).toHaveBeenCalledOnce();
  expect(inner.pairingTransport).toBeNull();
  expect(inner.deploy.pendingRootResponse).toBeNull();
  expect(inner.pendingDictations.size).toBe(0);
  expect(inner.deploy.pendingDeployEnrolls.size).toBe(0);
  for (const row of families) expect([...at(inner, row.map).entries()]).toEqual([]);
  expect(inner.usageTimer).toBeNull();
  expect(inner.deploy.rootResponseTimer).toBeNull();
  expect(vi.getTimerCount()).toBe(0);
  conn.dispose();
  expect(vi.getTimerCount()).toBe(0);
  vi.advanceTimersByTime(1_000_000);
  expect(events).toEqual(before);
});

const superseding = [
  {
    name: 'found', map: 'files.pendingFound', handler: 'files.noteFoundTranscript', type: 'found_transcript',
    send: (c: Conn, name: string) => c.askFoundTranscript(`found/${name}`, undefined)!,
    body: (nonce: string, name: string) => ({ nonce, model_id: `found/${name}`, records: [], from: 0, end: 0, size: 0 }),
    event: (nonce: string, name: string) => ({ kind: 'found-transcript', foundId: `found/${name}`, nonce, cursor: 'tail', page: { nonce, model_id: `found/${name}`, records: [], from: 0, end: 0, size: 0 } }),
  },
  {
    name: 'launch-models', map: 'files.pendingLaunchModels', handler: 'files.noteLaunchModels', type: 'launch_models_answer',
    send: (c: Conn, _name: string) => c.askLaunchModels({ harness: 'claude-code' })!,
    body: (nonce: string, _name: string) => ({ nonce, models: [], recent: [], unreachable: false }),
    event: (nonce: string, _name: string) => ({ kind: 'launch-models', nonce, answer: { nonce, models: [], recent: [], unreachable: false } }),
  },
  {
    name: 'app', map: 'files.pendingApps', handler: 'files.noteAppAnswer', type: 'app_ready',
    send: (c: Conn, name: string) => c.sendOpenApp('m1', name, 'screen'),
    body: (nonce: string, name: string) => ({ nonce, model_id: 'm1', path: name, name, origin: 'https://example.test', started: true }),
    event: (nonce: string, name: string) => ({ kind: 'app-ready', modelId: 'm1', path: name, nonce, name, origin: 'https://example.test', started: true }),
  },
] as const;

it.each(superseding)('$name supersession drops late A, accepts B and clears both deadlines', (row) => {
  vi.useFakeTimers();
  const { conn, inner, events } = fixture();
  const a = row.send(conn, 'a');
  expect(vi.getTimerCount()).toBe(1);
  const b = row.send(conn, 'b');
  expect(a).not.toBe(b);
  expect([...at(inner, row.map).keys()]).toEqual([b]);
  expect(vi.getTimerCount()).toBe(1);
  at(inner, row.handler)(frame(row.type, row.body(a, 'a')));
  expect(events).toEqual([]);
  expect([...at(inner, row.map).keys()]).toEqual([b]);
  at(inner, row.handler)(frame(row.type, row.body(b, 'b')));
  expect(events).toEqual([row.event(b, 'b')]);
  expect([...at(inner, row.map).keys()]).toEqual([]);
  expect(vi.getTimerCount()).toBe(0);
  vi.advanceTimersByTime(1_000_000);
  expect(events).toEqual([row.event(b, 'b')]);
  conn.dispose();
});

it.each(superseding)('$name throwing linked send retains A without its deadline', (row) => {
  vi.useFakeTimers();
  const { conn, inner, events, transport } = fixture();
  const a = row.send(conn, 'a');
  expect(vi.getTimerCount()).toBe(1);
  vi.spyOn(transport, 'send').mockImplementation(() => { throw new Error('send failed'); });
  expect(() => row.send(conn, 'b')).toThrow('send failed');
  expect([...at(inner, row.map).keys()]).toEqual([a]);
  expect(vi.getTimerCount()).toBe(0);
  expect(events).toEqual([]);
  vi.advanceTimersByTime(1_000_000);
  expect(events).toEqual([]);
  at(inner, row.handler)(frame(row.type, row.body(a, 'a')));
  expect(events).toEqual([row.event(a, 'a')]);
  expect([...at(inner, row.map).keys()]).toEqual([]);
  conn.dispose();
});

it('an app boundary refusal consumes the current open without a nonce', () => {
  vi.useFakeTimers();
  const { conn, inner, events } = fixture();
  const nonce = conn.sendOpenApp('m1', 'a', 'screen');
  inner.files.noteAppBoundary(frame('refused', { command: 'open_app', because: 'stale' }));
  expect(events).toEqual([{ kind: 'app-refused-boundary', modelId: 'm1', path: 'a', nonce, reason: 'stale' }]);
  expect(inner.files.pendingApps.size).toBe(0);
  expect(vi.getTimerCount()).toBe(0);
  vi.runAllTimers();
  expect(events).toHaveLength(1);
  conn.dispose();
});

it('closing an app cancels its open and ignores a later answer', () => {
  vi.useFakeTimers();
  const { conn, inner, events, transport } = fixture();
  const send = vi.spyOn(transport, 'send');
  const nonce = conn.sendOpenApp('m1', 'a', 'screen');
  conn.sendCloseApp('m1', 'a', 'screen');
  expect(send).toHaveBeenCalledTimes(2);
  expect(inner.files.pendingApps.size).toBe(0);
  expect(vi.getTimerCount()).toBe(0);
  inner.files.noteAppAnswer(frame('app_ready', superseding[2].body(nonce, 'a')));
  vi.runAllTimers();
  expect(events).toEqual([]);
  conn.dispose();
});

it('a launch-model refusal settles only its matching pending nonce', () => {
  vi.useFakeTimers();
  const { conn, inner, events } = fixture();
  const nonce = conn.askLaunchModels({ harness: 'claude-code' })!;
  inner.files.noteLaunchModelsRefusal(frame('refused', { command: 'launch_models', because: 'stale', nonce: 'other' }));
  expect(events).toEqual([]);
  expect(inner.files.pendingLaunchModels.has(nonce)).toBe(true);
  expect(vi.getTimerCount()).toBe(1);
  inner.files.noteLaunchModelsRefusal(frame('refused', { command: 'launch_models', because: 'stale', nonce }));
  expect(events).toEqual([{ kind: 'launch-models-refused', nonce, because: 'stale' }]);
  expect(inner.files.pendingLaunchModels.size).toBe(0);
  expect(vi.getTimerCount()).toBe(0);
  vi.runAllTimers();
  expect(events).toHaveLength(1);
  conn.dispose();
});

describe('timed request ownership', () => {
  it.each(families)('$name preserves its no-link outcome', (row) => {
    vi.useFakeTimers();
    const { conn, inner, events } = fixture();
    inner.transport = null;
    inner.session = null;
    if (row.noLink === 'throws') expect(() => row.send(conn)).toThrow();
    else if (row.noLink === 'not-sent') {
      row.send(conn);
      expect([...at(inner, row.map).entries()]).toHaveLength(0);
      expect(vi.getTimerCount()).toBe(0);
      expect(events).toEqual([expect.objectContaining({ kind: row.name, modelId: 'm1', state: 'not-sent', nonce: expect.stringMatching(/^[0-9a-f]{16}$/) })]);
    }
    else if (row.noLink === 'empty') {
      expect(row.send(conn)).toBe('');
      expect([...at(inner, row.map).entries()]).toHaveLength(0);
      expect(vi.getTimerCount()).toBe(0);
      expect(events).toHaveLength(0);
    }
    else if (row.noLink === 'null') {
      expect(row.send(conn)).toBeNull();
      expect([...at(inner, row.map).entries()]).toHaveLength(0);
      expect(vi.getTimerCount()).toBe(0);
      expect(events).toHaveLength(0);
    }
    else {
      expect(row.send(conn)).toEqual(expect.any(String));
      vi.runAllTimers();
      expect(events).toContainEqual(expect.objectContaining({ kind: 'app-unanswered' }));
    }
    conn.dispose();
  });
  it.each(families.filter((row) => 'handler' in row))('$name answers only its own live nonce once', (row) => {
    if (!('handler' in row)) throw new Error('missing handler');
    vi.useFakeTimers();
    const { conn, inner, events } = fixture();
    const nonce = row.send(conn);
    expect(nonce).toBeTruthy();
    const answer = (n: string) => frame(row.type, { nonce: n, model_id: 'm1', native_generation: 1, request_id: 'r1', result: 'accepted', results: [], device_id: 'd1', ok: true });
    const before = events.length;
    at(inner, row.handler)(frame(row.type, { nonce: 4 }));
    expect([...at(inner, row.map).entries()]).toHaveLength(1);
    at(inner, row.handler)(answer('wrong'));
    expect(events).toHaveLength(before);
    expect([...at(inner, row.map).entries()]).toHaveLength(1);
    expect(vi.getTimerCount()).toBe(1);
    at(inner, row.handler)(answer(nonce!));
    expect([...at(inner, row.map).entries()]).toHaveLength(0);
    expect(vi.getTimerCount()).toBe(0);
    expect(events).toHaveLength(before + 1);
    at(inner, row.handler)(answer(nonce!));
    vi.runAllTimers();
    expect(events).toHaveLength(before + 1);
    const late = row.send(conn)!;
    const beforeTimeout = events.length;
    vi.runAllTimers();
    expect([...at(inner, row.map).entries()]).toHaveLength(0);
    expect(events).toHaveLength(beforeTimeout + 1);
    const afterTimeout = events.length;
    at(inner, row.handler)(answer(late));
    expect(events).toHaveLength(afterTimeout);
    conn.dispose();
  });
  it.each(families.filter((row) => row.disposal === 'clears'))('$name is cancelled by disposal', (row) => {
    vi.useFakeTimers();
    const { conn, inner, events } = fixture();
    row.send(conn);
    expect([...at(inner, row.map).entries()]).toHaveLength(1);
    conn.dispose();
    expect(vi.getTimerCount()).toBe(0);
    const count = events.length;
    vi.runAllTimers();
    expect([...at(inner, row.map).entries()]).toHaveLength(0);
    expect(events).toHaveLength(count);
  });
});

it.each([
  { name: 'stop', send: (c: Conn, model: string) => c.sendStop(model), map: 'lifecycle.pendingStops', handler: 'lifecycle.noteStopAck', type: 'stop_ack' },
  { name: 'resume', send: (c: Conn, model: string) => c.sendResume(model), map: 'lifecycle.pendingResumes', handler: 'lifecycle.noteResumeAck', type: 'resume_ack' },
  { name: 'harness-model', send: (c: Conn, model: string) => c.sendSetHarnessModel(model, model === 'first' ? 'sonnet' : 'opus'), map: 'pendingHarnessModels', handler: 'noteHarnessModelAck', type: 'harness_model_ack' },
  { name: 'approval', send: (c: Conn, model: string) => c.sendApproval(model, model, { decision: 'allow' }), map: 'lifecycle.pendingApprovals', handler: 'lifecycle.noteApprovalAck', type: 'approval_ack' },
  { name: 'native-cancel', send: (c: Conn, model: string) => c.sendCancelNative(model, 1), map: 'lifecycle.pendingNativeCancels', handler: 'lifecycle.noteCancelNativeAck', type: 'cancel_native_ack' },
])('$name duplicate nonce preserves the first deadline without leaking the rejected one', (row) => {
  vi.useFakeTimers();
  const first = fixture();
  const second = fixture();
  vi.spyOn(crypto, 'getRandomValues').mockImplementation((bytes) => bytes);
  const collide = (f: ReturnType<typeof fixture>) => {
    const nonce = row.send(f.conn, 'first');
    expect(() => row.send(f.conn, 'second')).toThrow('pending request key already exists');
    expect([...at(f.inner, row.map).entries()]).toEqual([[nonce, expect.objectContaining({ modelId: 'first' })]]);
    expect(vi.getTimerCount()).toBe(1);
    return nonce;
  };
  const nonce = collide(first);
  at(first.inner, row.handler)(frame(row.type, { nonce, model_id: 'first', request_id: 'first', native_generation: 1, result: 'accepted' }));
  expect([...at(first.inner, row.map).entries()]).toHaveLength(0);
  expect(vi.getTimerCount()).toBe(0);
  expect(first.events).toContainEqual(expect.objectContaining({ kind: row.name, modelId: 'first', nonce, state: 'acknowledged' }));
  const afterAck = first.events.length;
  vi.runAllTimers();
  expect(first.events).toHaveLength(afterAck);
  first.conn.dispose();

  collide(second);
  second.conn.dispose();
  expect(vi.getTimerCount()).toBe(0);
  const afterDispose = second.events.length;
  vi.runAllTimers();
  expect(second.events).toHaveLength(afterDispose);
});

it('a launch nonce collision retains the first request without leaking its rejected timer', () => {
  vi.useFakeTimers();
  const { conn, inner, events } = fixture();
  vi.spyOn(crypto, 'getRandomValues').mockImplementation((bytes) => bytes);
  const nonce = conn.sendLaunch('', false, 'claude-code', 'first', false);
  expect(() => conn.sendLaunch('', false, 'claude-code', 'second', false)).toThrow('pending request key already exists');
  expect([...inner.lifecycle.pendingLaunches.entries()]).toHaveLength(1);
  expect(vi.getTimerCount()).toBe(1);
  inner.lifecycle.noteLaunchAck(frame('launch_ack', { nonce, result: 'started' }));
  expect(vi.getTimerCount()).toBe(0);
  expect(events.filter((e) => e.kind === 'launch').map((e) => e.state)).toEqual(['pending', 'acknowledged']);
  vi.runAllTimers();
  expect(events.filter((e) => e.kind === 'launch')).toHaveLength(2);
  conn.dispose();
});

it('hasPendingForget reflects only outstanding requests for the requested model', () => {
  vi.useFakeTimers();
  const { conn, inner } = fixture();
  const first = conn.sendForget('first');
  conn.sendForget('second');
  expect(conn.hasPendingForget('first')).toBe(true);
  expect(conn.hasPendingForget('second')).toBe(true);
  expect(conn.hasPendingForget('other')).toBe(false);
  inner.lifecycle.noteForgetAck(frame('forget_ack', { nonce: first, result: 'forgotten' }));
  expect(conn.hasPendingForget('first')).toBe(false);
  expect(conn.hasPendingForget('second')).toBe(true);
  vi.runAllTimers();
  expect(conn.hasPendingForget('second')).toBe(false);
  conn.dispose();
});

it('a revoke nonce collision retains the first device without emitting pending or leaking a timer', () => {
  vi.useFakeTimers();
  const { conn, inner, events } = fixture();
  vi.spyOn(crypto, 'getRandomValues').mockImplementation((bytes) => bytes);
  const nonce = conn.sendRevoke('first');
  expect(nonce).toBeTruthy();
  expect(() => conn.sendRevoke('second')).toThrow('pending request key already exists');
  expect([...inner.pendingRevokes.entries()]).toEqual([[nonce, { deviceId: 'first' }]]);
  expect(vi.getTimerCount()).toBe(1);
  expect(events).toEqual([]);
  inner.noteRevokeAck(frame('revoke_ack', { nonce, device_id: 'first', ok: true }));
  expect(events).toEqual([{ kind: 'revoke-acked', deviceId: 'first', nonce, ok: true, reason: null }]);
  expect(vi.getTimerCount()).toBe(0);
  vi.runAllTimers();
  expect(events).toHaveLength(1);
  conn.dispose();
});

it.each(families.filter((row) => ['stop', 'compact', 'harness-model', 'launch', 'resume', 'forget', 'forget-many', 'native-cancel', 'approval'].includes(row.name)))('$name pending is emitted synchronously before the send returns', (row) => {
  vi.useFakeTimers();
  const { conn } = fixture();
  let returned = false;
  let observed = false;
  conn.on((event) => {
    if ('state' in event && event.state === 'pending') {
      expect(returned).toBe(false);
      observed = true;
    }
  });
  row.send(conn);
  returned = true;
  expect(observed).toBe(true);
  conn.dispose();
});

async function resumedConn(stopAckTimeoutMs: number) {
  const serverKey = x25519.utils.randomSecretKey();
  const transports: Array<{ sent: (string | Uint8Array)[]; feed: (b: Uint8Array) => void; drop: () => void }> = [];
  const conn = new Conn({ keys: generateDeviceKeys(), cache: new TraceCache(8), stopAckTimeoutMs, connect: () => {
    let binary: (b: Uint8Array) => void = () => {};
    let closed: () => void = () => {};
    const sent: (string | Uint8Array)[] = [];
    const transport: Transport = { send: (x) => sent.push(x), onBinary: (cb) => { binary = cb; }, onText: () => {}, onClose: (cb) => { closed = cb; }, close: () => {} };
    transports.push({ sent, feed: (b) => binary(b), drop: () => closed() });
    return transport;
  } });
  const events: ConnEvent[] = [];
  conn.on((event) => events.push(event));
  const starting = conn.resume({ serverPubHex: hex(x25519.getPublicKey(serverKey)), deviceId: 'dd', wsUrl: 'wss://h/ws' });
  const establish = (index: number) => {
    const responder = new IKResponder(serverKey);
    responder.readMsg1(transports[index]!.sent[1] as Uint8Array);
    transports[index]!.feed(responder.writeMsg2());
    return responder.intoSession();
  };
  establish(0);
  await starting;
  return { conn, events, transports, establish };
}

it('a pending stop times out while its real connection is down', async () => {
  vi.useFakeTimers();
  const { conn, events, transports } = await resumedConn(200);
  const nonce = conn.sendStop('m1');
  transports[0]!.drop();
  expect(events).toContainEqual({ kind: 'status', state: 'reconnecting' });
  await vi.advanceTimersByTimeAsync(200);
  expect(events).toContainEqual(expect.objectContaining({ kind: 'stop', nonce, state: 'unacknowledged' }));
  expect(transports).toHaveLength(1);
  conn.dispose();
});

it('a queued forget-many settles without sending or throwing when the active operation times out disconnected', async () => {
  vi.useFakeTimers();
  const { conn, events, transports } = await resumedConn(200);
  const active = conn.sendForgetMany(['active']);
  const queued = conn.sendForgetMany(['queued']);
  transports[0]!.drop();
  expect(events).toContainEqual({ kind: 'status', state: 'reconnecting' });
  await vi.advanceTimersByTimeAsync(200);
  expect(events.filter((event) => event.kind === 'forget-many'
    && event.state === 'unacknowledged')).toEqual([
    { kind: 'forget-many', modelIds: ['active'], nonce: active, state: 'unacknowledged' },
    { kind: 'forget-many', modelIds: ['queued'], nonce: queued, state: 'unacknowledged' },
  ]);
  expect(transports).toHaveLength(1);
  conn.dispose();
});

it('disposal after a real disconnect cancels reconnect and request deadlines idempotently', async () => {
  vi.useFakeTimers();
  const { conn, events, transports } = await resumedConn(200);
  conn.sendStop('m1');
  conn.noteHeartbeat();
  transports[0]!.drop();
  expect(vi.getTimerCount()).toBe(3);
  const before = [...events];
  conn.dispose();
  conn.dispose();
  expect(vi.getTimerCount()).toBe(0);
  await vi.advanceTimersByTimeAsync(1_000_000);
  expect(events).toEqual(before);
  expect(transports).toHaveLength(1);
});

it('a real reconnect resubscribes and preserves a pending stop until its ack', async () => {
  vi.useFakeTimers();
  const { conn, events, transports, establish } = await resumedConn(20_000);
  conn.subscribe('control', 'live');
  const nonce = conn.sendStop('m1');
  transports[0]!.drop();
  await vi.advanceTimersByTimeAsync(500);
  expect(transports).toHaveLength(2);
  const server = establish(1);
  await vi.advanceTimersByTimeAsync(0);
  expect(events.filter((e) => e.kind === 'status').map((e) => e.state)).toEqual(['connecting', 'live', 'reconnecting', 'connecting', 'live']);
  const subscription = JSON.parse(new TextDecoder().decode(server.decrypt(transports[1]!.sent[2] as Uint8Array)));
  expect(subscription).toMatchObject({ op: 'subscribe', channel: 'control' });
  transports[1]!.feed(server.encrypt(new TextEncoder().encode(JSON.stringify({ op: 'frame', frame: frame('stop_ack', { nonce, result: 'stopped' }) }))));
  expect(events).toContainEqual(expect.objectContaining({ kind: 'stop', nonce, state: 'acknowledged', result: 'stopped' }));
  await vi.advanceTimersByTimeAsync(20_000);
  expect(events.flatMap((e) => e.kind === 'stop' && e.nonce === nonce ? [e.state] : [])).toEqual(['pending', 'acknowledged']);
  conn.dispose();
});

it.each([
  { name: 'approval request', kind: 'approval', map: 'lifecycle.pendingApprovals', send: (c: Conn) => c.sendApproval('m1', 'r1', { decision: 'allow' }), handler: 'lifecycle.noteApprovalAck', type: 'approval_ack', wrong: { request_id: 'other' }, right: { request_id: 'r1' } },
  { name: 'native generation', kind: 'native-cancel', map: 'lifecycle.pendingNativeCancels', send: (c: Conn) => c.sendCancelNative('m1', 1), handler: 'lifecycle.noteCancelNativeAck', type: 'cancel_native_ack', wrong: { native_generation: 2 }, right: { native_generation: 1 } },
  { name: 'native target', kind: 'native-cancel', map: 'lifecycle.pendingNativeCancels', send: (c: Conn) => c.sendCancelNative('m1', 1), handler: 'lifecycle.noteCancelNativeAck', type: 'cancel_native_ack', wrong: { model_id: 'other', native_generation: 1 }, right: { native_generation: 1 } },
])('$name requires the full match predicate', (row) => {
  vi.useFakeTimers();
  const { conn, inner, events } = fixture();
  const nonce = row.send(conn);
  const count = events.length;
  const body = { nonce, model_id: 'm1', result: 'accepted' };
  at(inner, row.handler)(frame(row.type, { ...body, ...row.wrong }));
  expect(events).toHaveLength(count);
  expect([...at(inner, row.map).entries()]).toHaveLength(1);
  expect(vi.getTimerCount()).toBe(1);
  at(inner, row.handler)(frame(row.type, { ...body, ...row.right }));
  expect(events).toHaveLength(count + 1);
  expect(vi.getTimerCount()).toBe(0);
  vi.runAllTimers();
  expect(events).toHaveLength(count + 1);
  const lateNonce = row.send(conn);
  const pendingCount = events.length;
  at(inner, row.handler)(frame(row.type, { ...body, nonce: lateNonce, ...row.wrong }));
  expect(events).toHaveLength(pendingCount);
  expect([...at(inner, row.map).entries()]).toHaveLength(1);
  expect(vi.getTimerCount()).toBe(1);
  vi.runAllTimers();
  expect(events).toContainEqual(expect.objectContaining({ kind: row.kind, nonce: lateNonce, state: 'unacknowledged' }));
  expect([...at(inner, row.map).entries()]).toHaveLength(0);
  conn.dispose();
});

it.each(['read', 'preview'] as const)('%s keeps the previous entry answerable after an offline supersession', (kind) => {
  vi.useFakeTimers();
  const { conn, inner, events } = fixture();
  const nonce = kind === 'read' ? conn.sendRead('m1', 'a')! : conn.sendPreview('m1', 'a');
  inner.transport = null;
  inner.session = null;
  expect(() => kind === 'read' ? conn.sendRead('m1', 'b') : conn.sendPreview('m1', 'b')).toThrow();
  vi.runAllTimers();
  expect(events).toHaveLength(0);
  if (kind === 'read') inner.files.noteReadAnswer(frame('file_listing', { nonce, path: 'a', entries: [] }));
  else inner.files.notePreviewAnswer(frame('preview_ready', { nonce, token: 't', kind: 'pdf' }));
  expect(events).toContainEqual(expect.objectContaining({ kind: kind === 'read' ? 'file-listing' : 'preview-ready' }));
  conn.dispose();
});

it('a matching malformed read reports an error and releases its queued window', () => {
  vi.useFakeTimers();
  const { conn, inner, events } = fixture();
  const nonce = conn.sendRead('m1', 'a', 0)!;
  expect(conn.sendRead('m1', 'a', 10)).toBeNull();
  inner.files.noteReadAnswer(frame('file_listing', { nonce, path: 'a', entries: 'invalid' }));
  expect(events).toContainEqual(expect.objectContaining({ kind: 'error', about: 'files' }));
  expect(inner.files.pendingReads.has(nonce)).toBe(false);
  expect(inner.files.queuedRead).toBeNull();
  expect(inner.files.pendingReads.size).toBe(1);
  expect(vi.getTimerCount()).toBe(1);
  expect(events).toContainEqual({ kind: 'read-queue-released', modelId: 'm1', path: 'a', offset: 10 });
  vi.runAllTimers();
  expect(events.filter((e) => e.kind === 'read-unanswered')).toEqual([{ kind: 'read-unanswered', modelId: 'm1', path: 'a' }]);
  expect(inner.files.pendingReads.size).toBe(0);
  conn.dispose();
});

it('a matching read answer releases only the newest queued window after the answer', () => {
  vi.useFakeTimers();
  const { conn, inner, events, transport } = fixture();
  const send = vi.spyOn(transport, 'send');
  const first = conn.sendRead('m1', 'a', 0)!;
  expect(conn.sendRead('m1', 'a', 10)).toBeNull();
  expect(conn.sendRead('m1', 'a', 20)).toBeNull();
  expect(send).toHaveBeenCalledTimes(1);
  expect(inner.files.queuedRead).toEqual({ modelId: 'm1', path: 'a', offset: 20 });
  inner.files.noteReadAnswer(frame('file_listing', { nonce: first, path: 'a', entries: [] }));
  expect(send).toHaveBeenCalledTimes(2);
  const message = JSON.parse(new TextDecoder().decode(send.mock.calls[1]![0] as Uint8Array));
  expect(message.frame.body).toMatchObject({ model_id: 'm1', path: 'a', offset: 20 });
  expect(events).toEqual([
    { kind: 'file-listing', modelId: 'm1', path: 'a', entries: [] },
    { kind: 'read-queue-released', modelId: 'm1', path: 'a', offset: 20 },
  ]);
  expect(inner.files.queuedRead).toBeNull();
  expect(vi.getTimerCount()).toBe(1);
  conn.dispose();
});

// Discard a timed-out read's queued follow-up. Sending it to the silent server would
// restore loading state after the screen already reported failure.
it('read timeout drops its queue; a different target supersedes the next queued read', () => {
  vi.useFakeTimers();
  const { conn, inner, events, transport } = fixture();
  const send = vi.spyOn(transport, 'send');
  const first = conn.sendRead('m1', 'a', 0)!;
  expect(conn.sendRead('m1', 'a', 10)).toBeNull();
  expect(send).toHaveBeenCalledTimes(1);
  vi.runAllTimers();
  expect(events).toEqual([{ kind: 'read-unanswered', modelId: 'm1', path: 'a' }]);
  expect(inner.files.queuedRead).toBeNull();
  expect(inner.files.pendingReads.size).toBe(0);
  expect(send).toHaveBeenCalledTimes(1);
  inner.files.noteReadAnswer(frame('file_listing', { nonce: first, path: 'a', entries: [] }));
  expect(events).toHaveLength(1);
  expect(send).toHaveBeenCalledTimes(1);

  const prior = conn.sendRead('m1', 'a', 0)!;
  expect(conn.sendRead('m1', 'a', 30)).toBeNull();
  const current = conn.sendRead('m2', 'a', 0)!;
  expect(current).not.toBe(prior);
  expect(send).toHaveBeenCalledTimes(3);
  expect(inner.files.queuedRead).toBeNull();
  expect([...inner.files.pendingReads.keys()]).toEqual([current]);
  expect(vi.getTimerCount()).toBe(1);
  inner.files.noteReadAnswer(frame('file_listing', { nonce: prior, path: 'a', entries: [] }));
  expect(events).toHaveLength(1);
  inner.files.noteReadAnswer(frame('file_listing', { nonce: current, path: 'a', entries: [] }));
  expect(events).toEqual([
    { kind: 'read-unanswered', modelId: 'm1', path: 'a' },
    { kind: 'file-listing', modelId: 'm2', path: 'a', entries: [] },
  ]);
  expect(send).toHaveBeenCalledTimes(3);
  expect(vi.getTimerCount()).toBe(0);
  conn.dispose();
});

it.each([
  ['names no token', { kind: 'pdf' }],
  ['is of kind html', { token: 't', kind: 'html' }],
] as const)('a matching preview answer that %s leaves its deadline to report unanswered', (_what, body) => {
  vi.useFakeTimers();
  const { conn, inner, events } = fixture();
  const nonce = conn.sendPreview('m1', 'a');
  inner.files.notePreviewAnswer(frame('preview_ready', { nonce, ...body }));
  expect(events).toHaveLength(0);
  expect(inner.files.pendingPreviews.has(nonce)).toBe(true);
  expect(vi.getTimerCount()).toBe(1);
  vi.runAllTimers();
  expect(events).toEqual([{ kind: 'preview-unanswered', modelId: 'm1', path: 'a' }]);
  expect(inner.files.pendingPreviews.size).toBe(0);
  conn.dispose();
});

it('an offline root decline retains its deadline and reports unanswered', async () => {
  vi.useFakeTimers();
  const { conn, inner, events } = fixture();
  const command = { request_id: 'r1', argv: ['id'], cwd: '/' };
  inner.deploy.noteRootCard(frame('root_card', { ...command, requested_at: 1, expires_at: 2 }, 'update'));
  inner.transport = null;
  inner.session = null;
  await expect(conn.sendRootResponse(command, 'decline')).rejects.toThrow();
  expect(inner.deploy.pendingRootResponse).toEqual({ requestId: 'r1', nonce: expect.any(String) });
  const nonce = inner.deploy.pendingRootResponse.nonce;
  expect(vi.getTimerCount()).toBe(1);
  vi.runAllTimers();
  expect(events).toEqual([{ kind: 'root-unanswered', requestId: 'r1', nonce }]);
  expect(inner.deploy.pendingRootResponse).toBeNull();
  conn.dispose();
});

it.each(['browse', 'deploy-enrol'] as const)('offline %s inserts a timerless owner before throwing', (kind) => {
  vi.useFakeTimers();
  const { conn, inner, events } = fixture();
  inner.transport = null;
  inner.session = null;
  expect(() => kind === 'browse' ? conn.sendBrowse('a') : conn.sendDeployEnroll('key')).toThrow();
  const pending = kind === 'browse' ? inner.files.pendingBrowse : inner.deploy.pendingDeployEnrolls;
  expect(pending.size).toBe(1);
  expect(vi.getTimerCount()).toBe(0);
  const nonce = [...pending.keys()][0];
  if (kind === 'browse') inner.files.noteListing(frame('listing', { nonce, path: 'a', parent: null, entries: [] }));
  else inner.deploy.noteFingerprintAnswer(frame('deploy_fingerprint', { nonce, fingerprint: 'f' }, 'update'));
  expect(events).toContainEqual(expect.objectContaining({ kind: kind === 'browse' ? 'listing' : 'deploy-fingerprint' }));
  expect((kind === 'browse' ? inner.files.pendingBrowse : inner.deploy.pendingDeployEnrolls).size).toBe(0);
  conn.dispose();
});

it('offline usage returns null without arming a deadline', () => {
  vi.useFakeTimers();
  const { conn, inner, events } = fixture();
  inner.transport = null;
  inner.session = null;
  expect(conn.sendUsageLimits()).toBeNull();
  expect(inner.usageTimer).toBeNull();
  expect(vi.getTimerCount()).toBe(0);
  expect(events).toHaveLength(0);
  conn.dispose();
});

it('accepts a legacy listing without consuming the outstanding tagged browse', () => {
  const setTimer = vi.spyOn(globalThis, 'setTimeout');
  const { conn, inner, events } = fixture();
  conn.sendBrowse('a');
  const nonce = [...inner.files.pendingBrowse.keys()][0];
  inner.files.noteListing(frame('listing', { path: 'legacy', parent: null, entries: [] }));
  expect(inner.files.pendingBrowse.has(nonce)).toBe(true);
  inner.files.noteListing(frame('listing', { path: 'tagged', parent: null, entries: [], nonce }));
  expect(events.filter((e) => e.kind === 'listing').map((e) => e.path)).toEqual(['legacy', 'tagged']);
  expect(inner.files.pendingBrowse.size).toBe(0);
  expect(setTimer).not.toHaveBeenCalled();
  conn.dispose();
});

it('deploy enrolment supersedes and correlates without a deadline', () => {
  const setTimer = vi.spyOn(globalThis, 'setTimeout');
  const { conn, inner, events } = fixture();
  const first = conn.sendDeployEnroll('first');
  const second = conn.sendDeployEnroll('second');
  inner.deploy.noteFingerprintAnswer(frame('deploy_fingerprint', { nonce: first, fingerprint: 'old' }, 'update'));
  inner.deploy.noteFingerprintAnswer(frame('deploy_fingerprint', { nonce: second, fingerprint: 'new' }, 'update'));
  expect(events).toEqual([{ kind: 'deploy-fingerprint', fingerprint: 'new', nonce: second }]);
  expect(inner.deploy.pendingDeployEnrolls.size).toBe(0);
  expect(setTimer).not.toHaveBeenCalled();
  conn.dispose();
});

it.each(specialized.filter((row) => row.deadline))('$name deadline is disposed', async (row) => {
  vi.useFakeTimers();
  const { conn, inner, events } = fixture();
  if (row.name === 'usageTimer') conn.sendUsageLimits();
  else {
    const command = { request_id: 'r1', argv: ['id'], cwd: '/' };
    inner.deploy.noteRootCard(frame('root_card', { ...command, requested_at: 1, expires_at: 2 }, 'update'));
    await conn.sendRootResponse(command, 'decline');
  }
  expect(at(inner, row.name)).not.toBeNull();
  conn.dispose();
  expect(vi.getTimerCount()).toBe(0);
  const count = events.length;
  vi.runAllTimers();
  expect(events).toHaveLength(count);
  expect(at(inner, row.name)).toBeNull();
});

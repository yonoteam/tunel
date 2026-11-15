/**
 * A `request_refused` ends whichever request this device holds under its
 * nonce, at once, with the outcome that request's own deadline gives. Nothing
 * new is drawn: the phone already says what it says when a deadline passes,
 * and a refusal is that same silence, learned early.
 */
import { afterEach, describe, expect, it, vi } from 'vitest';
import 'fake-indexeddb/auto';
import { saveDeployKey } from '../src/store.js';
import { generateDeployKey, wrapDeployKey } from '../src/deploy-identity.js';
import type { Conn, ConnEvent } from '../src/conn.js';
import { PROTO_V, type Frame } from '../src/wire.js';
import { pairedConn, serverSend, ROOT_CARD, SNAP, rootFrame } from './helpers/conn-fixture.js';

vi.mock('@vendor/@noble/hashes/argon2.js', async () => (await import('./helpers/fast-argon2.js')).fastArgon2Module());

afterEach(() => { vi.clearAllTimers(); vi.useRealTimers(); });

function refusal(nonce: string, command = 'whatever'): Frame {
  return {
    v: PROTO_V, channel: 'control', seq: 0, ts: 1, type: 'request_refused',
    content_type: 'application/json', body: { command, nonce },
  };
}

type Linked = ReturnType<typeof pairedConn>;

function deliver(link: Linked, frame: Frame): void {
  serverSend(link.feed, link.serverSession, { op: 'frame', frame });
}

interface Family {
  name: string;
  /** The private field holding this family's deadline, or null where the
   *  deadline is not this connection's (deploy enrolment). */
  deadline: string | null;
  start: (conn: Conn, link: Linked) => Promise<string>;
  outcome: (nonce: string) => ConnEvent;
}

const families: Family[] = [
  {
    name: 'stop', deadline: 'stopAckTimeoutMs', start: async (c) => c.sendStop('m1'),
    outcome: (nonce) => ({ kind: 'stop', modelId: 'm1', nonce, mode: 'stop', state: 'unacknowledged' }),
  },
  {
    name: 'compact', deadline: 'compactAckTimeoutMs', start: async (c) => c.sendCompact('m1'),
    outcome: (nonce) => ({ kind: 'compact', modelId: 'm1', nonce, state: 'unacknowledged' }),
  },
  {
    name: 'harness model', deadline: 'harnessModelAckTimeoutMs',
    start: async (c) => c.sendSetHarnessModel('m1', 'sonnet'),
    outcome: (nonce) => ({
      kind: 'harness-model', modelId: 'm1', harnessModel: 'sonnet', nonce, state: 'unacknowledged',
    }),
  },
  {
    name: 'launch', deadline: 'launchAckTimeoutMs',
    start: async (c) => c.sendLaunch('proj', false, 'claude-code', '', false),
    outcome: (nonce) => ({ kind: 'launch', nonce, state: 'unacknowledged' }),
  },
  {
    name: 'resume', deadline: 'launchAckTimeoutMs', start: async (c) => c.sendResume('m1'),
    outcome: (nonce) => ({ kind: 'resume', modelId: 'm1', nonce, state: 'unacknowledged' }),
  },
  {
    name: 'forget', deadline: 'stopAckTimeoutMs', start: async (c) => c.sendForget('m1'),
    outcome: (nonce) => ({ kind: 'forget', modelId: 'm1', nonce, state: 'unacknowledged' }),
  },
  {
    // The first batch goes out under the operation's own nonce.
    name: 'forget-many', deadline: 'stopAckTimeoutMs', start: async (c) => c.sendForgetMany(['m1', 'm2']),
    outcome: (nonce) => ({ kind: 'forget-many', modelIds: ['m1', 'm2'], nonce, state: 'unacknowledged' }),
  },
  {
    name: 'approval', deadline: 'approvalAckTimeoutMs',
    start: async (c) => c.sendApproval('m1', 'r1', { decision: 'allow' }),
    outcome: (nonce) => ({ kind: 'approval', modelId: 'm1', requestId: 'r1', nonce, state: 'unacknowledged' }),
  },
  {
    name: 'native cancel', deadline: 'stopAckTimeoutMs', start: async (c) => c.sendCancelNative('m1', 3)!,
    outcome: (nonce) => ({
      kind: 'native-cancel', modelId: 'm1', nativeGeneration: 3, nonce, state: 'unacknowledged',
    }),
  },
  {
    name: 'revoke', deadline: 'revokeAckTimeoutMs', start: async (c) => c.sendRevoke('d1')!,
    outcome: (nonce) => ({ kind: 'revoke-unanswered', deviceId: 'd1', nonce }),
  },
  {
    name: 'finished children', deadline: 'finishedAnswerTimeoutMs',
    start: async (c) => c.sendFinishedChildrenList('m1')!,
    outcome: (nonce) => ({ kind: 'finished-children-unanswered', nonce }),
  },
  {
    name: 'resolve paths', deadline: 'resolveAnswerTimeoutMs',
    start: async (c) => { expect(c.sendResolvePaths('m1', ['a.md'], 'resolve-n1')).toBe(true); return 'resolve-n1'; },
    outcome: (nonce) => ({ kind: 'resolve-paths-unanswered', modelId: 'm1', nonce }),
  },
  {
    name: 'read', deadline: 'readAnswerTimeoutMs', start: async (c) => c.sendRead('m1', 'notes.md')!,
    outcome: () => ({ kind: 'read-unanswered', modelId: 'm1', path: 'notes.md' }),
  },
  {
    name: 'preview', deadline: 'previewAnswerTimeoutMs', start: async (c) => c.sendPreview('m1', 'doc.pdf'),
    outcome: () => ({ kind: 'preview-unanswered', modelId: 'm1', path: 'doc.pdf' }),
  },
  {
    name: 'found transcript', deadline: 'foundTranscriptTimeoutMs',
    start: async (c) => c.askFoundTranscript('found/1', undefined)!,
    outcome: (nonce) => ({ kind: 'found-transcript-unanswered', foundId: 'found/1', nonce }),
  },
  {
    name: 'launch models', deadline: 'launchModelsAnswerTimeoutMs',
    start: async (c) => c.askLaunchModels({ harness: 'claude-code' })!,
    outcome: (nonce) => ({ kind: 'launch-models-unanswered', nonce }),
  },
  {
    name: 'app open', deadline: 'appOpenTimeoutMs', start: async (c) => c.sendOpenApp('m1', 'site', 's1'),
    outcome: (nonce) => ({ kind: 'app-unanswered', modelId: 'm1', path: 'site', nonce }),
  },
  {
    name: 'root decline', deadline: 'approvalAckTimeoutMs',
    start: async (c, link) => {
      deliver(link, rootFrame(3, 'root_card', ROOT_CARD));
      return (await c.sendRootResponse(SNAP, 'decline'))!;
    },
    outcome: (nonce) => ({ kind: 'root-unanswered', requestId: ROOT_CARD.request_id, nonce }),
  },
  {
    name: 'deploy enrolment', deadline: null, start: async (c) => c.sendDeployEnroll('ab'.repeat(32)),
    outcome: (nonce) => ({ kind: 'deploy-enroll-unanswered', nonce }),
  },
];

describe('request_refused', () => {
  it('covers every family the brief names', () => {
    expect(families).toHaveLength(19);
  });

  it.each(families)('a refusal ends whichever request holds its nonce, with that request\'s deadline outcome: $name', async (row) => {
    vi.useFakeTimers();
    const link = pairedConn();
    const { conn, events } = link;
    const nonce = await row.start(conn, link);
    expect(typeof nonce).toBe('string');
    const before = events.length;

    deliver(link, refusal(nonce));

    expect(events.slice(before)).toEqual([row.outcome(nonce)]);
    expect(vi.getTimerCount(), 'the deadline was left armed').toBe(0);
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    const deadline = row.deadline === null ? 0 : (conn as any)[row.deadline] as number;
    vi.advanceTimersByTime(deadline + 1);
    expect(events.slice(before), 'the deadline spoke a second time').toEqual([row.outcome(nonce)]);
  });

  it('a refusal naming a root approval leaves it waiting', async () => {
    // Real timers: unwrapping the deploy key awaits work fake timers would
    // hold, and an approval arms no deadline to advance past.
    const link = pairedConn();
    const { conn, events } = link;
    await saveDeployKey(await wrapDeployKey(generateDeployKey().signPriv, '2468'));
    deliver(link, rootFrame(3, 'root_card', ROOT_CARD));
    const nonce = (await conn.sendRootResponse(SNAP, 'approve', '2468'))!;
    const before = events.length;

    deliver(link, refusal(nonce, 'root_response'));

    expect(events.slice(before)).toEqual([]);
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    expect((conn as any).pendingRootResponse).toEqual({ requestId: ROOT_CARD.request_id, nonce });
    // The updater's result still ends it, as it does without a refusal.
    deliver(link, rootFrame(4, 'root_result', {
      request_id: ROOT_CARD.request_id, outcome: 'ran', exit_code: 0,
    }));
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    expect((conn as any).pendingRootResponse).toBeNull();
  });

  it('a refusal naming no pending nonce changes nothing', () => {
    vi.useFakeTimers();
    const link = pairedConn();
    const { conn, events } = link;
    const stop = conn.sendStop('m1');
    const preview = conn.sendPreview('m1', 'doc.pdf');
    const before = events.length;

    deliver(link, refusal('nobody-sent-this'));
    deliver(link, { ...refusal(stop), body: { command: 'stop' } });
    deliver(link, { ...refusal(stop), body: { command: 'stop', nonce: '' } });

    expect(events.slice(before)).toEqual([]);
    // Both are still waiting, each on its own deadline.
    expect(vi.getTimerCount()).toBe(2);
    deliver(link, refusal(preview));
    expect(events.slice(before)).toEqual([{ kind: 'preview-unanswered', modelId: 'm1', path: 'doc.pdf' }]);
  });

  it('a refusal never reaches the cache or the model', () => {
    const link = pairedConn();
    const { conn, events, cache } = link;
    const stop = conn.sendStop('m1');
    const before = events.length;

    deliver(link, refusal(stop));
    deliver(link, refusal('nobody-sent-this'));
    deliver(link, { ...refusal('x'), body: 'not an object' });

    expect(events.slice(before).filter((e) => e.kind === 'frame')).toEqual([]);
    expect(cache.frames('control')).toEqual([]);
    conn.dispose();
  });
});

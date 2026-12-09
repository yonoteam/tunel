import { afterEach, expect, test, vi } from 'vitest';
import { pairedConn, readReader, serverSend, rootFrame } from './helpers/conn-fixture.js';

afterEach(() => vi.useRealTimers());

test('deploy decline is session authenticated and matches both nonce and request', async () => {
  vi.useFakeTimers();
  const { conn, events, feed, serverSession, sent } = pairedConn();
  const read = readReader(sent, serverSession, null);
  expect(await conn.sendDeployDecline('req-1')).toBe(true);
  const f = read()[0]!;
  expect(f.type).toBe('deploy_decline');
  expect(f.channel).toBe('update');
  const b = f.body as { request_id: string; nonce: string };
  expect(b.request_id).toBe('req-1');
  expect(b.nonce).toBeTruthy();
  expect(f.body).not.toHaveProperty('payload');
  const answer = (body: unknown, channel = 'update') => serverSend(feed, serverSession,
    { op: 'frame', frame: { ...rootFrame(0, 'deploy_decline_answer', body), channel } });
  answer({ ...b, request_id: 'other', result: 'cancelled' });
  answer({ ...b, nonce: 'other', result: 'cancelled' });
  answer({ ...b, result: 'cancelled' }, 'control');
  answer({ ...b, result: 'unknown' });
  expect(events.filter(e => e.kind === 'deploy-decline-answer')).toEqual([]);
  answer({ ...b, result: 'cancelled' });
  answer({ ...b, result: 'refused' });
  await vi.runOnlyPendingTimersAsync();
  expect(events.filter(e => e.kind === 'deploy-decline-answer')).toEqual([
    { kind: 'deploy-decline-answer', requestId: 'req-1', result: 'cancelled' },
  ]);
  conn.dispose();
});

test('deploy declines settle refused, unanswered and generic refusal once and disposal cancels deadlines', async () => {
  vi.useFakeTimers();
  const { conn, events, feed, serverSession, sent } = pairedConn();
  const read = readReader(sent, serverSession, null);
  for (const result of ['refused', 'unanswered', 'generic', 'disposed']) {
    expect(await conn.sendDeployDecline(result)).toBe(true);
    const b = read().at(-1)!.body as { nonce: string };
    if (result === 'refused') serverSend(feed, serverSession, { op: 'frame',
      frame: rootFrame(0, 'deploy_decline_answer', { ...b, result }) });
    if (result === 'generic') serverSend(feed, serverSession, { op: 'frame',
      frame: { ...rootFrame(0, 'request_refused', { command: 'deploy_decline', nonce: b.nonce }), channel: 'control' } });
    if (result === 'disposed') conn.dispose();
    await vi.runOnlyPendingTimersAsync();
  }
  expect(events.filter(e => e.kind === 'deploy-decline-answer')).toEqual([
    { kind: 'deploy-decline-answer', requestId: 'refused', result: 'refused' },
    { kind: 'deploy-decline-answer', requestId: 'unanswered', result: 'unanswered' },
    { kind: 'deploy-decline-answer', requestId: 'generic', result: 'unanswered' },
  ]);
  expect(await conn.sendDeployDecline('offline')).toBe(false);
});

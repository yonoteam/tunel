/**
 * The wire half of a model switch: what goes out, what correlates, and what a
 * silence becomes.
 *
 * The paired-connection harness is `helpers/conn-fixture.ts`, shared with
 * `conn.test.ts` and the other request-family suites; this suite runs it with
 * the 64-record cache it always used.
 */
import { test, expect, vi, describe } from 'vitest';
import { parseActivity, parseHarnessModelAck, parserFor } from '../src/frame-body.js';
import { PROTO_V, type Frame } from '../src/wire.js';
import { pairedConn, serverSend } from './helpers/conn-fixture.js';

function ackFrame(nonce: string, result: string, detail?: string): Frame {
  return {
    v: PROTO_V, channel: 'control', model_id: 'm1', seq: 0, ts: Date.now(),
    type: 'harness_model_ack', content_type: 'application/json',
    body: { model_id: 'm1', nonce, result, ...(detail !== undefined ? { detail } : {}) },
  };
}

describe('asking for a different model', () => {
  test('the ask is signed, so neither the action nor the model can be changed in transit', () => {
    const { conn, sent, serverSession } = pairedConn({ cacheSize: 64 });
    conn.sendSetHarnessModel('m1', 'sonnet');
    const decoded = JSON.parse(
      new TextDecoder().decode(serverSession.decrypt(sent[sent.length - 1] as Uint8Array)),
    ) as { op: string; frame: Frame };
    expect(decoded.frame.type).toBe('set_harness_model');
    const body = decoded.frame.body as { payload: string; sig: string };
    expect(body.sig).toBeTruthy();
    const payload = JSON.parse(body.payload) as Record<string, string>;
    // The action lives *inside* the signature, so a payload signed for one
    // command cannot be re-kinded into another on the way.
    expect(payload.action).toBe('set_harness_model');
    expect(payload.model_id).toBe('m1');
    // The harness's own word, carried exactly as it was offered: one harness
    // takes aliases and reports full ids, so anything mapped between the two
    // here would be a guess sitting inside a signature.
    expect(payload.harness_model).toBe('sonnet');
    expect(payload.nonce).toBeTruthy();
    conn.dispose();
  });

  test('a switch is pending until its own ack lands, and another device’s resolves nothing', () => {
    const { conn, events, feed, serverSession } = pairedConn({ cacheSize: 64 });
    const nonce = conn.sendSetHarnessModel('m1', 'sonnet');
    expect(events).toContainEqual({
      kind: 'harness-model', modelId: 'm1', harnessModel: 'sonnet', nonce, state: 'pending',
    });

    serverSend(feed, serverSession, { op: 'frame', frame: ackFrame('someone-elses', 'accepted') });
    expect(events.filter((e) => e.kind === 'harness-model').length).toBe(1);

    serverSend(feed, serverSession, { op: 'frame', frame: ackFrame(nonce, 'accepted') });
    expect(events).toContainEqual({
      kind: 'harness-model', modelId: 'm1', harnessModel: 'sonnet', nonce,
      state: 'acknowledged', result: 'accepted',
    });
    conn.dispose();
  });

  test('the server’s own sentence survives the ack', () => {
    // The two refusals are different facts, and only the server knows which
    // one this is — so it writes the sentence and this side carries it.
    const { conn, events, feed, serverSession } = pairedConn({ cacheSize: 64 });
    const detail = 'This session has not said which models it offers. Sessions started before the '
      + 'last update never will — stop and start it to change the model.';
    const nonce = conn.sendSetHarnessModel('m1', 'sonnet');
    serverSend(feed, serverSession, { op: 'frame', frame: ackFrame(nonce, 'refused', detail) });
    expect(events.find((e) => e.kind === 'harness-model' && e.state === 'acknowledged'))
      .toMatchObject({ result: 'refused', detail });
    conn.dispose();
  });

  test('busy comes back as its own word and never as a failure', () => {
    const { conn, events, feed, serverSession } = pairedConn({ cacheSize: 64 });
    const nonce = conn.sendSetHarnessModel('m1', 'sonnet');
    serverSend(feed, serverSession, { op: 'frame', frame: ackFrame(nonce, 'busy') });
    const acked = events.find((e) => e.kind === 'harness-model' && e.state === 'acknowledged');
    expect(acked).toMatchObject({ result: 'busy' });
    expect(acked).not.toMatchObject({ result: 'failed' });
    conn.dispose();
  });

  test('the phone’s own deadline outlasts the server’s, so one tap gives one outcome', () => {
    // The server waits three minutes and then *sweeps*, so its `unanswered` can
    // arrive up to a reconcile interval later still. A shorter deadline here
    // would fire first and the operator would be shown two outcomes for one tap.
    vi.useFakeTimers();
    const { conn, events } = pairedConn({ cacheSize: 64 });
    const nonce = conn.sendSetHarnessModel('m1', 'sonnet');

    vi.advanceTimersByTime(210_000);
    expect(events.filter((e) => e.kind === 'harness-model' && e.state === 'unacknowledged').length)
      .toBe(0);

    vi.advanceTimersByTime(60_000);
    expect(events).toContainEqual({
      kind: 'harness-model', modelId: 'm1', harnessModel: 'sonnet', nonce, state: 'unacknowledged',
    });
    conn.dispose();
    vi.useRealTimers();
  });
});

describe('reading what the server said', () => {
  const bareRow = { id: 'm1', state: 'running', last_activity: 0 };

  test('a row carries the model and the list, and absent stays absent', () => {
    const full = parseActivity({
      models: [{ ...bareRow, harness_model: 'claude-opus-5', harness_models: ['opus', 'sonnet'] }],
    });
    expect(full.ok && full.value.models[0]).toMatchObject({
      harness_model: 'claude-opus-5', harness_models: ['opus', 'sonnet'],
    });
    // Not reported is a different fact from any value — it is what a shim older
    // than these fields looks like — so it must not be defaulted into one.
    const bare = parseActivity({ models: [bareRow] });
    expect(bare.ok && 'harness_model' in bare.value.models[0]!).toBe(false);
    expect(bare.ok && 'harness_models' in bare.value.models[0]!).toBe(false);
  });

  test('a list that is not a list of strings is refused rather than passed through', () => {
    // Every entry becomes a button that signs a switch, so a number in there
    // would be drawn as a model the operator could pick.
    expect(parseActivity({ models: [{ ...bareRow, harness_models: [1, 2] }] }).ok).toBe(false);
    expect(parseActivity({ models: [{ ...bareRow, harness_models: 'opus' }] }).ok).toBe(false);
    expect(parseActivity({ models: [{ ...bareRow, harness_model: 7 }] }).ok).toBe(false);
  });

  test('an ack with no result is refused, because every word means something different', () => {
    expect(parseHarnessModelAck({ model_id: 'm1', nonce: 'n1', result: 'busy' }).ok).toBe(true);
    expect(parseHarnessModelAck({ model_id: 'm1', nonce: 'n1' }).ok).toBe(false);
    expect(parseHarnessModelAck({ model_id: 'm1', result: 'busy' }).ok).toBe(false);
    expect(parseHarnessModelAck({ nonce: 'n1', result: 'busy' }).ok).toBe(false);
  });

  test('the kind is answered for, so it is not one still being cast and hoped over', () => {
    expect(parserFor('harness_model_ack')).toBeTypeOf('function');
  });
});

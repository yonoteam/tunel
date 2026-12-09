// Enumerate outcomes for two recorded sends, `a` then `b`, including late
// receipts and deadlines. Compare the chat slice and returned effects at each
// step without executing effects.
import { test, expect } from 'vitest';
import { initialState, type AppEvent } from '../../src/model/app-model.js';
import { recordSent } from '../../src/model/chat.js';
import type { AppState } from '../../src/model/types.js';
import { everyOrdering, orderings } from '../helpers/orderings.js';

const M = 'm';
const TEXT: Record<string, string> = { a: 'first words', b: 'second words' };

function chatAck(nonce: string, delivered: boolean): AppEvent {
  return { kind: 'frame', frame: {
    channel: 'control', type: 'chat_ack', seq: 1,
    body: { nonce, model_id: M, delivered, ...(delivered ? {} : { reason: 'no shim' }) },
  } } as never;
}
const overdue = (nonce: string): AppEvent => ({ kind: 'chat-receipt-overdue', nonce });

type Step = { label: string; nonce: string; event: AppEvent; ack?: { delivered: boolean } };
const STEPS: readonly Step[] = [
  { label: 'ack a delivered', nonce: 'a', event: chatAck('a', true), ack: { delivered: true } },
  { label: 'ack a undelivered', nonce: 'a', event: chatAck('a', false), ack: { delivered: false } },
  { label: 'overdue a', nonce: 'a', event: overdue('a') },
  { label: 'overdue b', nonce: 'b', event: overdue('b') },
  { label: 'ack b delivered', nonce: 'b', event: chatAck('b', true), ack: { delivered: true } },
  { label: 'ack b undelivered', nonce: 'b', event: chatAck('b', false), ack: { delivered: false } },
];
const SEQUENCES = orderings(STEPS, 4);

const START: AppState = {
  ...initialState,
  chat: recordSent(recordSent(initialState.chat, M, TEXT.a!, 'a').state, M, TEXT.b!, 'b').state,
};

test('the event set gives 360 sequences of four', () => {
  expect(SEQUENCES).toHaveLength(360);
});

// Receipt expiry provides no delivery evidence, so it must not set a failure
// reason or resend the message.
test('C1: an overdue receipt emits nothing and never sets a reason', () => {
  everyOrdering(START, SEQUENCES, (s) => s.event, (s) => s.label, (s) => s.event.kind === 'chat-receipt-overdue', (before, after, effects, where) => {
    expect(effects, where).toEqual([]);
    const now = after.chat.chats.get(M);
    if (now !== before.chat.chats.get(M)) expect(now?.reason, where).toBe('');
  });
});

// The latest send's receipt determines its displayed outcome even after
// the receipt deadline.
test('C2: after a receipt for the latest send, the line is what that receipt says', () => {
  everyOrdering(START, SEQUENCES, (s) => s.event, (s) => s.label, (s) => s.nonce === 'b' && s.ack !== undefined, (before, after, _e, where, _event, step) => {
    const line = after.chat.chats.get(M);
    if (step.ack!.delivered) {
      expect(line, where).toBeUndefined();
      return;
    }
    const prior = before.chat.chats.get(M);
    const known = before.chat.outstanding.has('b') || (prior?.nonce === 'b' && prior.unknown === true);
    expect(line, where).toEqual({ text: known ? TEXT.b : '', reason: 'no shim', nonce: 'b' });
  });
});

test('C3: a step for the older send leaves the line unchanged', () => {
  everyOrdering(START, SEQUENCES, (s) => s.event, (s) => s.label, (s) => s.nonce === 'a', (before, after, _e, where) => {
    expect(after.chat.chats, where).toEqual(before.chat.chats);
  });
});

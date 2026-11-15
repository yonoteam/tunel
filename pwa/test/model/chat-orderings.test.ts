// Every ordering of a small, explicit event set for one model's two chat
// sends, folded through `apply`. Two sends `a` then `b` are recorded for `m`,
// and each one's receipt can arrive (delivered or not), arrive late, or never
// arrive, in any order relative to the other's.
//
// What is inspected: the chat slice either side of each step, and the effects
// the step returned. Effects are never executed.
import { test, expect } from 'vitest';
import { initialState, type AppEvent } from '../../src/model/app-model.js';
import { recordSent } from '../../src/model/chat.js';
import type { AppState, Effect } from '../../src/model/types.js';
import { foldChecked, orderings } from '../helpers/orderings.js';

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

type Check = (step: Step, before: AppState, after: AppState, effects: readonly Effect[], where: string) => void;

/** Folds every sequence, calling `check` on each step `which` selects. Returns
 *  how many steps it checked, so a guard never met cannot pass by checking
 *  nothing. */
function everyOrdering(which: (step: Step) => boolean, check: Check): number {
  let checked = 0;
  for (const sequence of SEQUENCES) {
    foldChecked(START, sequence.map((s) => s.event), (before, _event, after, effects, i) => {
      const step = sequence[i]!;
      if (!which(step)) return;
      checked += 1;
      const where = `after [${sequence.slice(0, i + 1).map((s) => s.label).join(', ')}]`;
      check(step, before, after, effects, where);
    });
  }
  return checked;
}

test('the event set gives 360 sequences of four', () => {
  expect(SEQUENCES).toHaveLength(360);
});

// C1: a deadline passing never asks for anything (nothing is resent) and never
// says "not delivered": the line it may draw carries no reason.
test('C1: an overdue receipt emits nothing and never sets a reason', () => {
  const checked = everyOrdering((s) => s.event.kind === 'chat-receipt-overdue', (_step, before, after, effects, where) => {
    expect(effects, where).toEqual([]);
    const now = after.chat.chats.get(M);
    if (now !== before.chat.chats.get(M)) expect(now?.reason, where).toBe('');
  });
  expect(checked).toBeGreaterThan(0);
});

// C2: the latest send's receipt is the last word on its line, whenever it
// arrives, the deadline having passed or not.
test('C2: after a receipt for the latest send, the line is what that receipt says', () => {
  const checked = everyOrdering((s) => s.nonce === 'b' && s.ack !== undefined, (step, before, after, _e, where) => {
    const line = after.chat.chats.get(M);
    if (step.ack!.delivered) {
      expect(line, where).toBeUndefined();
      return;
    }
    const prior = before.chat.chats.get(M);
    const known = before.chat.outstanding.has('b') || (prior?.nonce === 'b' && prior.unknown === true);
    expect(line, where).toEqual({ text: known ? TEXT.b : '', reason: 'no shim', nonce: 'b' });
  });
  expect(checked).toBeGreaterThan(0);
});

// C3: anything about the older send, once the newer one is out, leaves the
// screen alone.
test('C3: a step for the older send leaves the line unchanged', () => {
  const checked = everyOrdering((s) => s.nonce === 'a', (_step, before, after, _e, where) => {
    expect(after.chat.chats, where).toEqual(before.chat.chats);
  });
  expect(checked).toBeGreaterThan(0);
});

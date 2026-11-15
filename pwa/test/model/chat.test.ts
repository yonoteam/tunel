import { test, expect } from 'vitest';
import {
  initialChat, send, recordSent, ack, draftChanged, receiptOverdue, CHAT_RECEIPT_TIMEOUT_MS,
} from '../../src/model/chat.js';
import type { ChatState } from '../../src/model/types.js';

/** A send recorded, without the deadline it asks for. */
const recorded = (...a: Parameters<typeof recordSent>): ChatState => recordSent(...a).state;

const chatAck = (nonce: string, delivered: boolean, reason?: string) => ({
  channel: 'control', type: 'chat_ack',
  body: { nonce, model_id: 'm1', delivered, ...(reason !== undefined ? { reason } : {}) },
}) as never;

test('a recorded send asks for its receipt deadline', () => {
  const t = recordSent(initialChat, 'm1', 'hello', 'n1');
  expect(t.effects).toEqual([{ kind: 'expire-chat-receipt', nonce: 'n1', after_ms: CHAT_RECEIPT_TIMEOUT_MS }]);
});

test('an overdue receipt marks only the latest send unknown and keeps its nonce', () => {
  const s = receiptOverdue(recorded(initialChat, 'm1', 'are you there?', 'n1'), 'n1');
  expect(s.chats.get('m1')).toEqual({ text: 'are you there?', reason: '', nonce: 'n1', unknown: true });
  expect(s.outstanding.has('n1')).toBe(false);
  expect(s.latestNonce.get('m1')).toBe('n1');
});

test('a receipt after the deadline replaces delivery unknown', () => {
  const overdue = receiptOverdue(recorded(initialChat, 'm1', 'are you there?', 'n1'), 'n1');
  // Delivered: the line goes, as it would for an on-time receipt.
  expect(ack(overdue, chatAck('n1', true)).chats.get('m1')).toBeUndefined();
  // Not delivered: the existing line, with the reason and the operator's own
  // words, exactly as an on-time refusal draws it.
  expect(ack(overdue, chatAck('n1', false, 'no shim')).chats.get('m1'))
    .toEqual({ text: 'are you there?', reason: 'no shim', nonce: 'n1' });
});

test('an overdue older send changes nothing on screen', () => {
  let s = recorded(initialChat, 'm1', 'first', 'n1');
  s = recorded(s, 'm1', 'second', 'n2');
  const after = receiptOverdue(s, 'n1');
  expect(after.chats).toEqual(s.chats);
  expect(after.outstanding.has('n1')).toBe(false);
  expect(after.outstanding.has('n2')).toBe(true);
});

test('a deadline that fires after its receipt arrived changes nothing', () => {
  const answered = ack(recorded(initialChat, 'm1', 'hello', 'n1'), chatAck('n1', true));
  expect(receiptOverdue(answered, 'n1')).toBe(answered);
});

test('sending again clears the previous failure before the new answer arrives', () => {
  let s = recorded(initialChat, 'm1', 'first', 'n1');
  s = ack(s, { channel: 'control', type: 'chat_ack',
    body: { nonce: 'n1', model_id: 'm1', delivered: false, reason: 'no shim' } } as never);
  expect(s.chats.get('m1')).toBeDefined();
  expect(send(s, 'm1', 'second').state.chats.get('m1')).toBeUndefined();
});

test('an older acknowledgement retires its own entry but does not change delivery state', () => {
  let s = recorded(initialChat, 'm1', 'first', 'n1');
  s = recorded(s, 'm1', 'second', 'n2');
  const after = ack(s, { channel: 'control', type: 'chat_ack',
    body: { nonce: 'n1', model_id: 'm1', delivered: false, reason: 'no shim' } } as never);
  expect(after.outstanding.has('n1')).toBe(false);   // retired
  expect(after.chats.get('m1')).toBeUndefined();     // but not marked failed
});

test('the newest acknowledgement marks the message with the text the device sent', () => {
  const s = recorded(initialChat, 'm1', 'hello', 'n1');
  const after = ack(s, { channel: 'control', type: 'chat_ack',
    body: { nonce: 'n1', model_id: 'm1', delivered: false, reason: 'no shim' } } as never);
  expect(after.chats.get('m1')).toEqual({ text: 'hello', reason: 'no shim', nonce: 'n1' });
});

test('a failure the server did not explain still says something', () => {
  const s = recorded(initialChat, 'm1', 'hello', 'n1');
  const after = ack(s, { channel: 'control', type: 'chat_ack',
    body: { nonce: 'n1', model_id: 'm1', delivered: false } } as never);
  expect(after.chats.get('m1')?.reason).toBe('try again.');
});

test('a draft is recorded against the model it was typed on', () => {
  const s = draftChanged(initialChat, 'm1', 'half a thou');
  expect(s.drafts.get('m1')).toBe('half a thou');
});

test('typing on one session does not disturb what another is holding', () => {
  let s = draftChanged(initialChat, 'm1', 'half a thou');
  // Opening a second session and typing into its own composer. The scrape this
  // replaced read whatever textarea happened to be on screen and filed it under
  // whichever session had just been opened, so the second session started life
  // holding the first one's words.
  s = draftChanged(s, 'm2', 'and something else');
  expect(s.drafts.get('m1')).toBe('half a thou');
  expect(s.drafts.get('m2')).toBe('and something else');
});

test('emptying the composer clears the draft rather than recording an empty one', () => {
  let s = draftChanged(initialChat, 'm1', 'half a thou');
  s = draftChanged(s, 'm1', '');
  expect(s.drafts.has('m1')).toBe(false);
});

test('a draft that becomes a chat is not still a draft', () => {
  const typed = draftChanged(initialChat, 'm1', 'check the resolver');
  // The composer empties itself the moment Send is slid, so a draft that has
  // left it must not be re-offered the next time the session is opened.
  const sent = send(typed, 'm1', 'check the resolver').state;
  expect(sent.drafts.has('m1')).toBe(false);
  const delivered = ack(recorded(sent, 'm1', 'check the resolver', 'n1'), {
    channel: 'control', type: 'chat_ack', body: { nonce: 'n1', model_id: 'm1', delivered: true },
  } as never);
  expect(delivered.drafts.has('m1')).toBe(false);
});

test('a draft typed after a send is not taken away by that send being acknowledged', () => {
  let s = send(draftChanged(initialChat, 'm1', 'first'), 'm1', 'first').state;
  s = recorded(s, 'm1', 'first', 'n1');
  // The field is free again the instant Send is slid, so the next message is
  // usually already half typed by the time the acknowledgement lands.
  s = draftChanged(s, 'm1', 'and now the second');
  const after = ack(s, { channel: 'control', type: 'chat_ack',
    body: { nonce: 'n1', model_id: 'm1', delivered: true } } as never);
  expect(after.drafts.get('m1')).toBe('and now the second');
});

test('recording a draft leaves the state it was handed alone', () => {
  const before = draftChanged(initialChat, 'm1', 'half a thou');
  draftChanged(before, 'm1', 'rewritten');
  expect(before.drafts.get('m1')).toBe('half a thou');
});

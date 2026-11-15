// @vitest-environment jsdom
//
// When the gears turn. Operator, verbatim: "change those messages to a little
// animation of two engines rotating in just above the text-box on the right.
// This does not apply to the messages that say 'thinking' but that one can
// actually read the content and see the model's thoughts, only to those that
// say 'unrecognised message' and that actually represent the model thinking."
//
// The rule: the session is running and the newest record that draws something
// or is a thinking signal is a thinking signal; a `result` always ends it. A
// Codex reasoning start may race just ahead of the control plane's successful-
// delivery echo for the same prompt, which must not hide that current signal.
import { test, expect } from 'vitest';
import { isThinkingNow } from '../../src/views/session-tail.js';
import type { SessionState } from '../../src/views/session-parts.js';
import type { Frame } from '../../src/wire.js';
import { measured } from '../helpers/measured.js';

const at = (seq: number, body: unknown, channel = 'trace/m1'): Frame =>
  ({ v: 1, channel, seq, ts: seq, type: 'trace', content_type: 'application/json', body });
const state = (frames: Frame[], over: Partial<SessionState> = {}): SessionState => ({
  mode: 'running', stateWord: 'running', frames, gap: null, stop: null, resume: null, chat: null, ...over,
});
const said = (text: string) => ({ type: 'assistant', message: { role: 'assistant', content: [{ type: 'text', text }] } });
const result = (text: string) => ({ type: 'result', subtype: 'success', result: text, is_error: false });
const operator = (text: string) => ({
  type: 'user', tunel_origin: 'operator', message: { role: 'user', content: [{ type: 'text', text }] },
});
const turnCompleted = (turnId: string) => ({
  type: 'tunel', subtype: 'codex_turn_completed', turn_id: turnId,
});

test('Claude thinking_tokens while running: thinking', () => {
  expect(isThinkingNow('m1', state([at(1, measured('claude system/thinking_tokens'))]))).toBe(true);
});

test('an empty thinking block while running: thinking', () => {
  expect(isThinkingNow('m1', state([at(1, measured('claude assistant empty thinking'))]))).toBe(true);
});

test('the model saying something after it: not thinking', () => {
  expect(isThinkingNow('m1', state([at(1, measured('claude system/thinking_tokens')), at(2, said('done'))]))).toBe(false);
});

test('Codex: a rate-limit update arriving mid-thought keeps the gears', () => {
  const frames = [at(1, measured('codex reasoning item/started')), at(2, measured('codex account/rateLimits/updated'))];
  expect(isThinkingNow('m1', state(frames, { harness: 'codex' }))).toBe(true);
});

test('Codex: the delivered prompt echo racing behind its reasoning start keeps the gears', () => {
  const frames = [at(1, measured('codex reasoning item/started')), at(2, operator('think-slowly'))];
  expect(isThinkingNow('m1', state(frames, { harness: 'codex' }))).toBe(true);
});

test('Codex: reasoning can complete before its delivered prompt echo and still keeps the gears', () => {
  const frames = [
    at(1, measured('codex reasoning item/started')),
    at(2, measured('codex reasoning item/completed')),
    at(3, operator('think-slowly')),
  ];
  expect(isThinkingNow('m1', state(frames, { harness: 'codex' }))).toBe(true);
});

test('Codex: a new prompt does not revive completed reasoning from the prior turn', () => {
  const frames = [
    at(1, measured('codex reasoning item/completed')),
    at(2, turnCompleted('turn-1')),
    at(3, operator('next turn')),
  ];
  expect(isThinkingNow('m1', state(frames, { harness: 'codex' }))).toBe(false);
});

test('Codex: a completed turn also bounds an unmatched earlier reasoning start', () => {
  const frames = [
    at(1, measured('codex reasoning item/started')),
    at(2, turnCompleted('turn-1')),
    at(3, operator('next turn')),
  ];
  expect(isThinkingNow('m1', state(frames, { harness: 'codex' }))).toBe(false);
});

test("Codex: a child's receipt in the parent's pane keeps the gears", () => {
  const receipt = { event_id: 'e1', raw: { method: 'item/completed', params: {
    threadId: 'child', turnId: 'u', item: { type: 'agentMessage', id: 'm', text: 'child words' } } } };
  const frames = [at(1, measured('codex reasoning item/started')), at(2, receipt)];
  expect(isThinkingNow('m1', state(frames, { harness: 'codex' }))).toBe(true);
});

test('a result repeating the reply draws nothing and still ends thinking', () => {
  const frames = [at(1, said('the answer')), at(2, measured('claude system/thinking_tokens')), at(3, result('the answer'))];
  expect(isThinkingNow('m1', state(frames))).toBe(false);
});

test('a result with other words ends thinking', () => {
  const frames = [at(1, measured('claude system/thinking_tokens')), at(2, result('something else'))];
  expect(isThinkingNow('m1', state(frames))).toBe(false);
});

test('a stopped session is not thinking', () => {
  expect(isThinkingNow('m1', state([at(1, measured('claude system/thinking_tokens'))], { stateWord: 'stopped' }))).toBe(false);
});

test('a session with nothing in it is not thinking', () => {
  expect(isThinkingNow('m1', state([]))).toBe(false);
});

test('an imported empty-thinking record is history, not thinking now', () => {
  const body = measured('claude assistant empty thinking');
  expect(isThinkingNow('m1', state([at(1, { type: 'imported', role: 'assistant', message: body.message })]))).toBe(false);
});

test('a record holding only a signal inside a wrapper draws nothing and is walked past', () => {
  const body = measured('claude assistant empty thinking');
  const frames = [at(1, measured('claude system/thinking_tokens')), at(2, { type: 'imported', role: 'assistant', message: body.message })];
  expect(isThinkingNow('m1', state(frames))).toBe(true);
});

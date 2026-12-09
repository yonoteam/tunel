import { test, it, expect } from 'vitest';
import { resumeStatusText, resumeBannerClass } from '../../src/views/session-status.js';
import {
  initialRefusals, noteRefusal, isRefusalFrame, MAX_REFUSALS,
  commandWord, refusalSentence, APP_REFUSAL_SENTENCE, readRefusalSentence,
  REFUSAL_SENTENCE, refusalLabel, refusalLine, COMMAND_WORDS,
} from '../../src/model/refusals.js';

const AT = 1_700_000_000_000;
test('slice setup failure explains why no App was started', () => {
  expect(APP_REFUSAL_SENTENCE['resource-safety-unavailable'])
    .toBe('Safety limits could not be set up. No app was started.');
});
test('a pickup safety refusal has the exact resident sentence and a halt tone', () => {
  const status = { state: 'acknowledged' as const, result: 'resource-safety-unavailable' };
  expect(resumeStatusText(status))
    .toBe('Couldn’t pick it up. Safety limits could not be set up.');
  expect(resumeBannerClass(status)).toBe('is-halt');
});
test('a pick-up refused for the sandbox says what to do at the desk, as a halt', () => {
  const status = { state: 'acknowledged' as const, result: 'sandbox-unavailable' };
  expect(resumeStatusText(status))
    .toBe('Couldn’t pick it up. The sandbox is missing or out of date. Run the installer again on the computer.');
  expect(resumeBannerClass(status)).toBe('is-halt');
});
const body = (over: Record<string, unknown> = {}) => ({ command: 'launch', because: 'wrong_type', ...over });

test('a refusal on the control channel is what this slice answers to', () => {
  const frame = { channel: 'control', type: 'refused' } as Parameters<typeof isRefusalFrame>[0];
  expect(isRefusalFrame(frame)).toBe(true);
  // Session-specific refusals render on that session's trace. Collect only
  // control-channel refusals on the list to avoid duplicate messages.
  expect(isRefusalFrame({ ...frame, channel: 'trace/m1' })).toBe(false);
  expect(isRefusalFrame({ ...frame, type: 'models' })).toBe(false);
});

test('a refused command is held with the moment it happened', () => {
  const t = noteRefusal(initialRefusals, body(), AT);
  expect(t.ok).toBe(true);
  expect(t.state.refused).toEqual([{ command: 'launch', because: 'wrong_type', at: AT }]);
});

test('the newest refusal is first, so the list reads downwards in time', () => {
  let s = noteRefusal(initialRefusals, body({ command: 'stop' }), AT).state;
  s = noteRefusal(s, body({ command: 'forget' }), AT + 1000).state;
  expect(s.refused.map((r) => r.command)).toEqual(['forget', 'stop']);
});

test('the oldest refusals are dropped rather than growing without bound', () => {
  let s = initialRefusals;
  for (let i = 0; i < MAX_REFUSALS + 3; i++) s = noteRefusal(s, body(), AT + i).state;
  expect(s.refused.length).toBe(MAX_REFUSALS);
  expect(s.refused[0]!.at).toBe(AT + MAX_REFUSALS + 2);
  expect(s.refused.at(-1)!.at).toBe(AT + 3);
});

test('a body missing either word is not recorded, and says why', () => {
  for (const bad of [{ command: 'stop' }, { because: 'malformed' }, {}, null, 'stop', 7]) {
    const t = noteRefusal(initialRefusals, bad, AT);
    expect(t.ok, JSON.stringify(bad)).toBe(false);
    expect(t.state).toBe(initialRefusals);
    expect(t.effects.map((e) => e.kind)).toEqual(['report-error']);
  }
});

test('a word this app has no sentence for is not shown as itself', () => {
  // Commands and reasons are closed server vocabularies. Unknown words have
  // no display sentence. Rendering them raw would expose protocol vocabulary
  // rather than an explanation for the operator. The wire record deliberately
  // carries no prose, so the app composes the explanation from its own tables.
  expect(noteRefusal(initialRefusals, body({ command: 'defenestrate' }), AT).ok).toBe(false);
  expect(noteRefusal(initialRefusals, body({ because: 'sideways' }), AT).ok).toBe(false);
});

it('has a word for the command a refused preview names', () => {
  expect(commandWord('preview')).not.toBe(undefined);
});

test('a refused dictation begin has a command word and remains readable', () => {
  expect(commandWord('dictate_begin')).toBe('Dictate');
  const refused = noteRefusal(initialRefusals, body({ command: 'dictate_begin' }), AT);
  expect(refused.ok).toBe(true);
  expect(refused.state.refused[0]?.command).toBe('dictate_begin');
});

test('every word the server can send has a sentence on this side', () => {
  // Update this table with the closed vocabularies in `crates/proto/src/link.rs`
  // or new words become unreadable frames. This manual list can omit additions;
  // `vectors.test.ts` detects them using exemplars from `RefusedCommand::ALL`
  // and `RefusalReason::ALL`.
  for (const w of [
    'stop', 'approval_response', 'launch', 'resume', 'forget', 'chat', 'notify',
    'deploy_response', 'deploy_enroll', 'preview', 'compact', 'set_harness_model',
    'revoke_device',
  ]) {
    expect(commandWord(w), w).toBeTruthy();
  }
  for (const w of [
    'missing_field', 'wrong_type', 'unknown_field', 'unknown_action', 'malformed',
    'unknown_model', 'stale', 'replayed',
  ]) {
    expect(refusalSentence(w), w).toBe(REFUSAL_SENTENCE[w as keyof typeof REFUSAL_SENTENCE]);
    expect(refusalSentence(w), w).toBeTruthy();
  }
});

test('the three refusals with a remedy say what it is, in the words that were approved', () => {
  // These requests have valid shapes. A stale command can be signed again
  // and a missing session can be started again. A replayed command has already
  // run. Keep the operator's approved sentences literal and independent of
  // `REFUSAL_SENTENCE` so rewording fails a test.
  expect(REFUSAL_SENTENCE.stale).toBe('It was signed too long ago. Send it again.');
  expect(REFUSAL_SENTENCE.replayed).toBe('It had already been carried out once.');
  expect(REFUSAL_SENTENCE.unknown_model)
    .toBe('It named a resident this computer is not running. Start it again.');
});

test('the words are the operator\'s, not the protocol\'s', () => {
  expect(commandWord('resume')).toBe('Pick up');
  expect(commandWord('forget')).toBe('Remove');
  expect(commandWord('approval_response')).toBe('Answer');
  expect(commandWord('chat')).toBe('Message');
  expect(commandWord('notify')).toBe('Alerts');
  expect(commandWord('deploy_response')).toBe('Answer deploy');
  expect(commandWord('deploy_enroll')).toBe('Enroll deploy key');
  expect(REFUSAL_SENTENCE.missing_field).toBe('It was not understood.');
  expect(REFUSAL_SENTENCE.unknown_field).toBe('It was not understood.');
});

test('a surplus field does not stop a refusal being read', () => {
  // Extra display fields grant no authority, so keep refusal parsing lenient.
  // Strict field validation belongs at authority-granting boundaries.
  const t = noteRefusal(initialRefusals, body({ device_id: 'phone-1' }), AT);
  expect(t.ok).toBe(true);
  expect(t.state.refused.length).toBe(1);
});
test('disk emergency and unavailable are distinct measured claims', () => {
  expect(APP_REFUSAL_SENTENCE['disk-emergency']).toBe('The disk is almost full. No app was started. Free space, then try again.');
  expect(APP_REFUSAL_SENTENCE['disk-safety-unavailable']).toBe('The disk could not be checked. No app was started. Try again.');
  const emergency = { state: 'acknowledged' as const, result: 'disk-emergency' };
  expect(resumeStatusText(emergency)).toBe('Couldn’t pick it up. The disk is almost full. Free space, then try again.');
  expect(resumeBannerClass(emergency)).toBe('is-halt');
  const unavailable = { state: 'acknowledged' as const, result: 'disk-safety-unavailable' };
  expect(resumeStatusText(unavailable)).toBe('Couldn’t pick it up. The disk could not be checked. Try again.');
  expect(resumeBannerClass(unavailable)).toBe('is-halt');
});

// The conversation's refusal boundary, the landing refusal block and the
// limits wait share one sentence per reason word. The three with a remedy keep
// the words the operator approved, "session" and "server" included.
test('each refusal reason reads as one full sentence', () => {
  expect(REFUSAL_SENTENCE).toEqual({
    missing_field: 'It was not understood.',
    wrong_type: 'It was not understood.',
    unknown_field: 'It was not understood.',
    unknown_action: 'It was not understood.',
    malformed: 'It was not understood.',
    unknown_model: 'It named a resident this computer is not running. Start it again.',
    stale: 'It was signed too long ago. Send it again.',
    replayed: 'It had already been carried out once.',
  });
});

test('a refused command is named, then said to be refused, with its reason as a sentence', () => {
  expect(refusalLine('stop', 'unknown_model'))
    .toBe('Stop was refused. It named a resident this computer is not running. Start it again.');
  expect(refusalLine('usage_limits', 'stale'))
    .toBe('Check limits was refused. It was signed too long ago. Send it again.');
  expect(refusalLabel('stop')).toBe('Stop refused');
  expect(refusalLabel('forget_many')).toBe('Remove selected refused');
});

test('a command or reason this build does not know is described, never quoted', () => {
  expect(refusalLabel('reboot')).toBe('Refused');
  expect(refusalLine('reboot', 'stale')).toBe('A command was refused. It was signed too long ago. Send it again.');
  expect(refusalLine('stop', 'cosmic_ray')).toBe('Stop was refused. It was not understood.');
  // Inherited names are unknown words, not lookups on the prototype chain.
  expect(refusalLabel('constructor')).toBe('Refused');
  expect(refusalLine('constructor', 'toString')).toBe('A command was refused. It was not understood.');
});

test('cancelling a sub-agent is called Cancel', () => {
  expect(COMMAND_WORDS.cancel_native).toBe('Cancel');
});

// Mutation: restore an old app refusal sentence or the old reader size sentence.
test('the app refusal table uses the approved words and keeps unchanged outcomes', () => {
  expect(APP_REFUSAL_SENTENCE).toEqual({
    'disk-emergency': 'The disk is almost full. No app was started. Free space, then try again.',
    'disk-safety-unavailable': 'The disk could not be checked. No app was started. Try again.',
    'resource-safety-unavailable': 'Safety limits could not be set up. No app was started.',
    'not-an-app': 'This folder is not an app.',
    'bad-manifest': 'The app’s settings file has a mistake.',
    'start-failed': 'The app’s command could not be started.',
    exited: 'Stopped while starting.',
    'not-ready': 'The app started but did not answer in time.',
    'entry-failed': 'Its first page did not load.',
    'listens-beyond-loopback': 'The app was reachable from your network, so it was stopped.',
    'refuses-framing': 'This app can’t be shown here.',
    'port-unavailable': 'The app’s address is in use by something else.',
    'no-free-port': 'Too many apps have been opened, and no address is free.',
  });
  expect(readRefusalSentence('too_large')).toBe('This file is too large to open.');
});

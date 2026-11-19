// The launch decision table: what a `launch` event means for the app, given
// what it currently knows.
import { test, expect } from 'vitest';
import {
  launchOutcome, phoneSized, LAUNCH_REFUSAL_SENTENCE, type LaunchEvent, type LaunchContext,
} from '../../src/model/launch-outcome.js';

const ctx = (browsing: boolean, pendingNonce: string | null, pendingName: string | null = null): LaunchContext =>
  ({ browsing, pendingNonce, pendingName });

test('an event for a nonce that is not the pending launch produces nothing', () => {
  const e: LaunchEvent = { kind: 'launch', nonce: 'other', state: 'pending' };
  expect(launchOutcome(ctx(true, 'mine'), e)).toEqual({});
});

test('pending puts no line on the landing, retires the last attempt\'s, and does not navigate', () => {
  const e: LaunchEvent = { kind: 'launch', nonce: 'mine', state: 'pending' };
  const action = launchOutcome(ctx(true, 'mine', 'reporter'), e);
  expect(action.openModel).toBeUndefined();
  expect(action.notice).toBeUndefined();
  expect(action.clearsNotice).toBe(true);
  // The browse screen the tap came from still says the launch is under way.
  expect(action.progress).toBe('starting…');
  // Pending never settles the launch — a later event with this nonce must
  // still be able to match it.
  expect(action.terminal).toBeFalsy();
});

test('a started launch navigates when the browser is still open, and says nothing', () => {
  const e: LaunchEvent = { kind: 'launch', nonce: 'mine', state: 'acknowledged', result: 'started', modelId: 'm3' };
  const action = launchOutcome(ctx(true, 'mine', 'reporter'), e);
  expect(action.openModel).toBe('m3');
  expect(action.notice).toBeUndefined();
  expect(action.clearsNotice).toBe(true);
});

test('a started launch does not navigate when the browser was closed, and still says nothing', () => {
  const e: LaunchEvent = { kind: 'launch', nonce: 'mine', state: 'acknowledged', result: 'started', modelId: 'm3' };
  const action = launchOutcome(ctx(false, 'mine', 'reporter'), e);
  expect(action.openModel).toBeUndefined();
  expect(action.notice).toBeUndefined();
});

test('a refusal names the resident, cut to its first clause, lower-cased, with no closing period', () => {
  const e: LaunchEvent = {
    kind: 'launch', nonce: 'mine', state: 'acknowledged', result: 'refused',
    reason: 'That folder is outside the allowed area.: /home/op/elsewhere',
  };
  const action = launchOutcome(ctx(true, 'mine', 'reporter'), e);
  expect(action.openModel).toBeUndefined();
  expect(action.notice).toBe('reporter not started: that folder is outside the allowed area');
});

test('a short server clause is drawn after the name as it came', () => {
  const e: LaunchEvent = {
    kind: 'launch', nonce: 'mine', state: 'acknowledged', result: 'refused', reason: 'folder missing',
  };
  expect(launchOutcome(ctx(true, 'mine', 'reporter'), e).notice).toBe('reporter not started: folder missing');
});

test('an acronym at the start of a reason keeps its capitals', () => {
  const e: LaunchEvent = {
    kind: 'launch', nonce: 'mine', state: 'acknowledged', result: 'refused', reason: 'MCP probe refused.',
  };
  expect(launchOutcome(ctx(true, 'mine', 'reporter'), e).notice).toBe('reporter not started: MCP probe refused');
});

test('busy is said on its own, without a name', () => {
  const e: LaunchEvent = {
    kind: 'launch', nonce: 'mine', state: 'acknowledged', result: 'refused', reason: 'Busy — try again.',
  };
  expect(launchOutcome(ctx(true, 'mine', 'reporter'), e).notice).toBe('Busy — try again.');
});

test('the canonical disk emergency refusal remains an exact standalone sentence', () => {
  const e: LaunchEvent = { kind: 'launch', nonce: 'mine', state: 'acknowledged', result: 'refused', reason: 'A writable filesystem is at Tunel’s emergency reserve. No resident was started. Free space, then try again.' };
  expect(launchOutcome(ctx(true, 'mine', 'cleanup'), e).notice).toBe('A writable filesystem is at Tunel’s emergency reserve. No resident was started. Free space, then try again.');
});

test('the canonical unavailable disk status remains distinct and unchanged', () => {
  const e: LaunchEvent = { kind: 'launch', nonce: 'mine', state: 'acknowledged', result: 'refused', reason: 'Tunel could not read the disk safety status. No resident was started. Try again shortly.' };
  expect(launchOutcome(ctx(true, 'mine', 'cleanup'), e).notice).toBe('Tunel could not read the disk safety status. No resident was started. Try again shortly.');
});

test('a launch refused for the sandbox shows the server\'s sentence whole, not as a clause', () => {
  const sentence = 'The sandbox on the server is missing or out of date. Run the installer again at the desk.';
  const e: LaunchEvent = { kind: 'launch', nonce: 'mine', state: 'acknowledged', result: 'refused', reason: sentence };
  expect(launchOutcome(ctx(true, 'mine', 'reporter'), e).notice).toBe(sentence);
});

test('a refusal reaches the user even after the browser it came from is closed', () => {
  const e: LaunchEvent = {
    kind: 'launch', nonce: 'mine', state: 'acknowledged', result: 'refused', reason: 'name already in use',
  };
  const action = launchOutcome(ctx(false, 'mine', 'reporter'), e);
  expect(action.openModel).toBeUndefined();
  expect(action.notice).toBe('reporter not started: name already in use');
});

test('a refusal with no reason still names the resident', () => {
  const e: LaunchEvent = { kind: 'launch', nonce: 'mine', state: 'acknowledged', result: 'refused' };
  const action = launchOutcome(ctx(true, 'mine', 'reporter'), e);
  expect(action.openModel).toBeUndefined();
  expect(action.notice).toBe('reporter not started.');
});

test('a refusal for a launch whose name could not be predicted says so without a name', () => {
  const e: LaunchEvent = {
    kind: 'launch', nonce: 'mine', state: 'acknowledged', result: 'refused', reason: 'folder missing',
  };
  expect(launchOutcome(ctx(true, 'mine', null), e).notice).toBe('Not started: folder missing');
});

test('an unacknowledged launch says nothing was heard and to check before retrying', () => {
  const e: LaunchEvent = { kind: 'launch', nonce: 'mine', state: 'unacknowledged' };
  const action = launchOutcome(ctx(false, 'mine', 'reporter'), e);
  expect(action.openModel).toBeUndefined();
  // Denies knowing either way, so it names no outcome and no resident.
  expect(action.notice).toBe('No answer. Check the list before retrying.');
});

// --- terminal: which events settle a launch, so the app knows when it is
// safe to clear the nonce it is waiting to hear about. ---

test('a started launch settles it', () => {
  const e: LaunchEvent = { kind: 'launch', nonce: 'mine', state: 'acknowledged', result: 'started', modelId: 'm3' };
  expect(launchOutcome(ctx(true, 'mine'), e).terminal).toBe(true);
});

test('a refusal settles it', () => {
  const e: LaunchEvent = {
    kind: 'launch', nonce: 'mine', state: 'acknowledged', result: 'refused',
    reason: 'm3 is already running there',
  };
  expect(launchOutcome(ctx(true, 'mine'), e).terminal).toBe(true);
});

test('unacknowledged settles it', () => {
  const e: LaunchEvent = { kind: 'launch', nonce: 'mine', state: 'unacknowledged' };
  expect(launchOutcome(ctx(false, 'mine'), e).terminal).toBe(true);
});

test('a stale terminal event for a launch that a newer one has superseded does not settle the newer nonce, so the newer launch is still delivered', () => {
  // Launch A is sent (pendingNonce would become 'nonceA' here); before it
  // resolves, the user launches again as B, which supersedes A as the nonce
  // the app is waiting to hear about — the same bookkeeping app.ts does in
  // its onLaunch handler.
  let pendingNonce: string | null = 'nonceB';

  // A's 30-second timeout finally arrives, late. Its nonce no longer matches
  // what's pending, so it must say nothing and settle nothing.
  const staleTimeoutForA: LaunchEvent = { kind: 'launch', nonce: 'nonceA', state: 'unacknowledged' };
  const staleAction = launchOutcome(ctx(false, pendingNonce), staleTimeoutForA);
  expect(staleAction).toEqual({});
  if (staleAction.terminal) pendingNonce = null; // mirrors app.ts's applyLaunch
  expect(pendingNonce).toBe('nonceB'); // must survive A's late arrival

  // B's real ack arrives next. It must still match and navigate, which would
  // not happen if A had wiped the pending nonce.
  const bAck: LaunchEvent = {
    kind: 'launch', nonce: 'nonceB', state: 'acknowledged', result: 'started', modelId: 'resident-b',
  };
  const bAction = launchOutcome(ctx(true, pendingNonce), bAck);
  expect(bAction.openModel).toBe('resident-b');
  expect(bAction.terminal).toBe(true);
});

test('a server error chain is cut to the clause a person needs', () => {
  expect(phoneSized('reading /home/op/Programs/my_projects/tunel/tmp/Unlistable: Permission denied'))
    .toBe('reading /home/op/Programs/my_projects/tunel/tmp/Unlistable');
});

// Operator (second card, 11 November): a launch refused because its model is no
// longer offered says "That model is no longer available. Pick another."
test('a model_not_offered refusal reads as the operator\'s sentence, whole', () => {
  const e: LaunchEvent = {
    kind: 'launch', nonce: 'mine', state: 'acknowledged', result: 'refused', reason: 'model_not_offered',
  };
  const action = launchOutcome(ctx(true, 'mine', 'reporter'), e);
  expect(action.notice).toBe('That model is no longer available. Pick another.');
  expect(action.notice).toBe(LAUNCH_REFUSAL_SENTENCE.model_not_offered);
  expect(action.terminal).toBe(true);
});

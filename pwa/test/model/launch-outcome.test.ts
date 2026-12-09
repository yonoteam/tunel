import { test, expect } from 'vitest';
import {
  launchOutcome, LAUNCH_REFUSAL_SENTENCE, type LaunchEvent, type LaunchContext,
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
  expect(action.progress).toBe('Starting reporter…');
  // Keep the nonce pending so the eventual outcome can still match it.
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

const refused = (reason: string): LaunchEvent =>
  ({ kind: 'launch', nonce: 'mine', state: 'acknowledged', result: 'refused', reason });

test('the progress line names the resident', () => {
  const e: LaunchEvent = { kind: 'launch', nonce: 'mine', state: 'pending' };
  expect(launchOutcome(ctx(true, 'mine', 'reporter'), e).progress).toBe('Starting reporter…');
  expect(launchOutcome(ctx(true, 'mine', 'notes 2'), e).progress).toBe('Starting notes 2…');
  expect(launchOutcome(ctx(true, 'mine', null), e).progress).toBe('Starting…');
});

test('each listed refusal reads <name> not started: <clause>, with nothing behind a ▸', () => {
  const cases: [string, string][] = [
    ['folder missing', 'reporter not started: folder missing.'],
    ['That folder is outside the allowed area.', 'reporter not started: that folder is outside the allowed area.'],
    ['Busy. Try again.', 'reporter not started: busy. Try again.'],
    ['A writable filesystem is at Tunel’s emergency reserve. No resident was started. Free space, then try again.',
      'reporter not started: the disk is almost full. Free space, then try again.'],
    ['Tunel could not read the disk safety status. No resident was started. Try again shortly.',
      'reporter not started: the disk could not be checked. Try again.'],
    ['The sandbox on the server is missing or out of date. Run the installer again at the desk.',
      'reporter not started: the sandbox is missing or out of date. Run the installer again on the computer.'],
    ['Tunel could not establish the shared resident safety boundary. No resident was started.',
      'reporter not started: safety limits could not be set up.'],
    ['model_not_offered', 'reporter not started: that model is no longer available. Pick another.'],
  ];
  for (const [reason, line] of cases) {
    expect(launchOutcome(ctx(true, 'mine', 'reporter'), refused(reason)).notice, reason).toEqual({ text: line });
  }
});

test('an unlisted refusal shows <name> not started. with the whole refusal behind the ▸', () => {
  const reason = 'reading /home/op/Programs/my_projects/tunel/tmp/Unlistable: Permission denied';
  const action = launchOutcome(ctx(true, 'mine', 'reporter'), refused(reason));
  expect(action.notice).toEqual({ text: 'reporter not started.', detail: reason });
  expect(action.terminal).toBe(true);
  expect(launchOutcome(ctx(true, 'mine', null), refused('MCP probe refused.')).notice)
    .toEqual({ text: 'Not started.', detail: 'MCP probe refused.' });
});

test('a refusal reaches the user even after the browser it came from is closed', () => {
  const e: LaunchEvent = {
    kind: 'launch', nonce: 'mine', state: 'acknowledged', result: 'refused', reason: 'name already in use',
  };
  const action = launchOutcome(ctx(false, 'mine', 'reporter'), e);
  expect(action.openModel).toBeUndefined();
  expect(action.notice).toEqual({ text: 'reporter not started: name already in use.' });
});

test('a refusal with no reason still names the resident', () => {
  const e: LaunchEvent = { kind: 'launch', nonce: 'mine', state: 'acknowledged', result: 'refused' };
  const action = launchOutcome(ctx(true, 'mine', 'reporter'), e);
  expect(action.openModel).toBeUndefined();
  expect(action.notice).toEqual({ text: 'reporter not started.' });
});

test('a refusal for a launch whose name could not be predicted says so without a name', () => {
  const e: LaunchEvent = {
    kind: 'launch', nonce: 'mine', state: 'acknowledged', result: 'refused', reason: 'folder missing',
  };
  expect(launchOutcome(ctx(true, 'mine', null), e).notice).toEqual({ text: 'Not started: folder missing.' });
});

test('an unacknowledged launch says nothing was heard and to check before retrying', () => {
  const e: LaunchEvent = { kind: 'launch', nonce: 'mine', state: 'unacknowledged' };
  const action = launchOutcome(ctx(false, 'mine', 'reporter'), e);
  expect(action.openModel).toBeUndefined();
  // Without acknowledgement, do not claim a launch outcome or name a resident.
  expect(action.notice).toEqual({ text: 'No answer. Check the list.' });
});

// Terminal outcomes allow the app to clear the pending launch nonce.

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
  // Seed launch B as pending after it supersedes unanswered launch A, as
  // `onLaunch` does in the app.
  let pendingNonce: string | null = 'nonceB';

  const staleTimeoutForA: LaunchEvent = { kind: 'launch', nonce: 'nonceA', state: 'unacknowledged' };
  const staleAction = launchOutcome(ctx(false, pendingNonce), staleTimeoutForA);
  expect(staleAction).toEqual({});
  if (staleAction.terminal) pendingNonce = null; // Apply the app's terminal-outcome rule.
  expect(pendingNonce).toBe('nonceB');

  // Clearing the nonce on A's timeout would prevent B's answer from matching
  // and navigating to its resident.
  const bAck: LaunchEvent = {
    kind: 'launch', nonce: 'nonceB', state: 'acknowledged', result: 'started', modelId: 'resident-b',
  };
  const bAction = launchOutcome(ctx(true, pendingNonce), bAck);
  expect(bAction.openModel).toBe('resident-b');
  expect(bAction.terminal).toBe(true);
});

test('a model_not_offered refusal settles the launch, and its word is one the vectors know', () => {
  const action = launchOutcome(ctx(true, 'mine', 'reporter'), refused('model_not_offered'));
  expect(action.notice).toEqual({ text: 'reporter not started: that model is no longer available. Pick another.' });
  expect(LAUNCH_REFUSAL_SENTENCE.model_not_offered).toBe('Not started: that model is no longer available. Pick another.');
  expect(action.terminal).toBe(true);
});

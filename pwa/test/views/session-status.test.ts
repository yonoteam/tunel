// @vitest-environment jsdom
import { test, expect } from 'vitest';
import {
  resumeStatusText, resumeBannerClass, resumeBannerIcon,
  stopStatusText, stopBannerClass, stopBannerIcon, stoppedDivider, isDefiniteResumeRefusal,
} from '../../src/views/session-status.js';
import type { StopStatus } from '../../src/views/types.js';
import type { SessionState } from '../../src/views/session.js';
// Entered through session-status.js, not through session.js — the entry
// order the app never uses, and the one that would expose it if
// `session-parts.ts` ever stopped being a leaf module.
import { COMPOSER_MAX_ROWS } from '../../src/views/session-parts.js';

const DERIVED = COMPOSER_MAX_ROWS * 2;

test('a top-level const derived from a shared constant is initialised', () => {
  expect(DERIVED).toBeGreaterThan(0);
});

// A word that falls through to `resumeStatusText`'s default branch reads as
// whatever that branch currently renders for it — derived from the branch
// itself, via a result no case names, rather than a copy of its wording
// pasted into the test. A copy goes stale the moment the branch's wording
// changes; deriving it can't. (A substring check on the raw word is the
// wrong test here: a good sentence for `starting` naturally says "starting
// up".)
const resumeFallbackFor = (result: string): string =>
  resumeStatusText({ state: 'acknowledged', result: ' x' }).replace(' x', result);

test('every pick-up outcome the server can send has a sentence of its own', () => {
  const outcomes = ['resumed', 'not-found', 'already-running', 'starting',
    'handing-off', 'in-use', 'no-session', 'unreachable', 'failed'];
  const said = new Set<string>();
  for (const result of outcomes) {
    const text = resumeStatusText({ state: 'acknowledged', result });
    expect(text, result).not.toBe(resumeFallbackFor(result));
    expect(said.has(text), `${result} repeats another outcome's sentence`).toBe(false);
    said.add(text);
  }
});

// `handing-off`, `in-use` and `unreachable` are definitive refusals, not
// something still to wait on — the banner tone must say so rather than
// reading as a spinner.
test('handing-off, in-use and unreachable read as a halt, not a wait', () => {
  for (const result of ['handing-off', 'in-use', 'unreachable']) {
    expect(resumeBannerClass({ state: 'acknowledged', result }), result).toBe('is-halt');
    expect(resumeBannerIcon({ state: 'acknowledged', result }).innerHTML, result)
      .toBe(resumeBannerIcon({ state: 'acknowledged', result: 'failed' }).innerHTML);
  }
});

// ---------- the stop side, previously untested — see the round's I-2 finding ----------
//
// Everything below asserts the sentence itself, not a substring of it: a
// `.toContain` on the first word would still pass with the rest of the
// sentence silently wrong, which is the exact gap this closes.

test('every stop outcome has its own exact sentence', () => {
  expect(stopStatusText({ state: 'pending', mode: 'stop' }))
    .toBe('Stopping…');
  expect(stopStatusText({ state: 'pending', mode: 'interrupt' }))
    .toBe('Interrupting…');
  expect(stopStatusText({ state: 'unacknowledged', mode: 'stop' }))
    .toBe('No answer — it may still be running. Try again.');
  expect(stopStatusText({ state: 'unacknowledged', mode: 'interrupt' }))
    .toBe('No answer — it may still be running. Try again.');
  expect(stopStatusText({ state: 'acknowledged', mode: 'stop', result: 'stopped' }))
    .toBe('Stopped.');
  expect(stopStatusText({ state: 'acknowledged', mode: 'stop', result: 'interrupted' }))
    .toBe('Interrupted.');
  expect(stopStatusText({ state: 'acknowledged', mode: 'stop', result: 'failed' }))
    .toBe('May still be running. Try Stop again.');
  expect(stopStatusText({ state: 'acknowledged', mode: 'stop', result: 'not-found' }))
    .toBe('Nothing was running to stop.');
  expect(stopStatusText({ state: 'acknowledged', mode: 'stop' }))
    .toBe('Failed (unknown). May still be running.');
  expect(stopStatusText({ state: 'acknowledged', mode: 'stop', result: 'something-new' }))
    .toBe('Failed (something-new). May still be running.');
});

test('stopBannerClass reads pending, halt and ok exactly where each outcome means it', () => {
  expect(stopBannerClass({ state: 'pending', mode: 'stop' })).toBe('is-pending');
  expect(stopBannerClass({ state: 'unacknowledged', mode: 'stop' })).toBe('is-halt');
  expect(stopBannerClass({ state: 'acknowledged', mode: 'stop', result: 'stopped' })).toBe('is-ok');
  expect(stopBannerClass({ state: 'acknowledged', mode: 'stop', result: 'interrupted' })).toBe('is-ok');
  expect(stopBannerClass({ state: 'acknowledged', mode: 'stop', result: 'failed' })).toBe('is-halt');
  expect(stopBannerClass({ state: 'acknowledged', mode: 'stop', result: 'not-found' })).toBe('is-pending');
  expect(stopBannerClass({ state: 'acknowledged', mode: 'stop' })).toBe('is-halt');
  expect(stopBannerClass({ state: 'acknowledged', mode: 'stop', result: 'something-new' })).toBe('is-halt');
});

// Matched one-for-one with `stopBannerIcon`'s own branch comment: a confirmed
// stop is a check, a failed one a warning, a silent server a cross, and
// everything still waiting a clock — the same icon within a branch, and a
// different one across branches.
test('stopBannerIcon matches its branch and only its branch', () => {
  const unacked: StopStatus = { state: 'unacknowledged', mode: 'stop' };
  const cross = stopBannerIcon(unacked);
  expect(stopBannerIcon({ state: 'unacknowledged', mode: 'interrupt' }).innerHTML).toBe(cross.innerHTML);

  const stoppedOk = stopBannerIcon({ state: 'acknowledged', mode: 'stop', result: 'stopped' });
  const interruptedOk = stopBannerIcon({ state: 'acknowledged', mode: 'stop', result: 'interrupted' });
  expect(interruptedOk.innerHTML).toBe(stoppedOk.innerHTML);

  const failed = stopBannerIcon({ state: 'acknowledged', mode: 'stop', result: 'failed' });
  const pending = stopBannerIcon({ state: 'pending', mode: 'stop' });
  const notFound = stopBannerIcon({ state: 'acknowledged', mode: 'stop', result: 'not-found' });
  expect(pending.innerHTML).toBe(notFound.innerHTML);

  // Every branch above is a genuinely different icon from every other.
  const distinct = [cross.innerHTML, stoppedOk.innerHTML, failed.innerHTML, pending.innerHTML];
  expect(new Set(distinct).size).toBe(distinct.length);
});

test('isDefiniteResumeRefusal is true for exactly the four definite refusals', () => {
  for (const result of ['in-use', 'unreachable', 'handing-off', 'failed']) {
    expect(isDefiniteResumeRefusal({ state: 'acknowledged', result }), result).toBe(true);
  }
  for (const result of ['resumed', 'not-found', 'already-running', 'starting', 'no-session', undefined, 'something-new']) {
    expect(isDefiniteResumeRefusal({ state: 'acknowledged', result }), String(result)).toBe(false);
  }
});

const stoppedState = (over: Partial<SessionState> = {}): SessionState => ({
  mode: 'stopped', stateWord: 'stopped', frames: [], gap: null, stop: null, resume: null, chat: null, ...over,
});

test('stoppedDivider is null outside stopped mode, and null with nothing to time it by', () => {
  const running: SessionState = { ...stoppedState(), mode: 'running', stateWord: 'running', stoppedAt: 1_000 };
  expect(stoppedDivider(running, 2_000)).toBeNull();
  expect(stoppedDivider(stoppedState(), 2_000)).toBeNull();
});

test('stoppedDivider prefers the last frame\'s own ts over the row\'s stoppedAt', () => {
  const now = 1_000_000;
  const fromRow = stoppedState({ stoppedAt: now });
  expect(stoppedDivider(fromRow, now)).toBe('stopped here · just now');

  const fromFrame = stoppedState({
    stoppedAt: now - 10 * 60 * 1000, // 10 minutes ago — must be ignored in favour of the frame
    frames: [{ v: 1, channel: 'trace/m1', seq: 1, ts: now, type: 'trace', content_type: 'application/json', body: {} }],
  });
  expect(stoppedDivider(fromFrame, now)).toBe('stopped here · just now');
});

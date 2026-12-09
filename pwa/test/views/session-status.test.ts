// @vitest-environment jsdom
import { test, expect } from 'vitest';
import {
  resumeStatusText, resumeBannerClass, resumeBannerIcon,
  stopStatusText, stopBannerClass, stopBannerIcon, isDefiniteResumeRefusal,
} from '../../src/views/session-status.js';
import type { StopStatus } from '../../src/views/types.js';
// Import through `session-status.js` before `session-parts.js` to expose
// initialization cycles if `session-parts.ts` stops being a leaf module.
import { COMPOSER_MAX_ROWS } from '../../src/views/session-parts.js';

const DERIVED = COMPOSER_MAX_ROWS * 2;

test('a top-level const derived from a shared constant is initialised', () => {
  expect(DERIVED).toBeGreaterThan(0);
});

// Derive fallback wording from an unrecognized outcome so the comparison
// stays valid when that wording changes. Checking for the raw outcome as
// a substring would reject valid wording such as starting up for `starting`.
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

test('a pick-up refused for safety, disk or sandbox says it could not be picked up and why', () => {
  expect(resumeStatusText({ state: 'acknowledged', result: 'resource-safety-unavailable' }))
    .toBe('Couldn’t pick it up. Safety limits could not be set up.');
  expect(resumeStatusText({ state: 'acknowledged', result: 'disk-emergency' }))
    .toBe('Couldn’t pick it up. The disk is almost full. Free space, then try again.');
  expect(resumeStatusText({ state: 'acknowledged', result: 'disk-safety-unavailable' }))
    .toBe('Couldn’t pick it up. The disk could not be checked. Try again.');
  expect(resumeStatusText({ state: 'acknowledged', result: 'sandbox-unavailable' }))
    .toBe('Couldn’t pick it up. The sandbox is missing or out of date. Run the installer again on the computer.');
});

// The `handing-off`, `in-use` and `unreachable` outcomes refuse the request.
// Their tone must not imply it is still pending.
test('handing-off, in-use and unreachable read as a halt, not a wait', () => {
  for (const result of ['handing-off', 'in-use', 'unreachable']) {
    expect(resumeBannerClass({ state: 'acknowledged', result }), result).toBe('is-halt');
    expect(resumeBannerIcon({ state: 'acknowledged', result }).innerHTML, result)
      .toBe(resumeBannerIcon({ state: 'acknowledged', result: 'failed' }).innerHTML);
  }
});

// Assert entire stop sentences. Checking only the first word would
// allow an incorrect explanation of whether the resident may still run.

test('every stop outcome has its own exact sentence', () => {
  expect(stopStatusText({ state: 'pending', mode: 'stop' }))
    .toBe('Stopping…');
  expect(stopStatusText({ state: 'pending', mode: 'interrupt' }))
    .toBe('Interrupting…');
  expect(stopStatusText({ state: 'unacknowledged', mode: 'stop' }))
    .toBe('No answer. It may still be running. Try again.');
  expect(stopStatusText({ state: 'unacknowledged', mode: 'interrupt' }))
    .toBe('No answer. It may still be running. Try again.');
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

// Check icons within and across branches: confirmed stops use a check,
// a warning for failures and for requests nobody answered, and a clock for
// pending or not-found requests.
test('stopBannerIcon matches its branch and only its branch', () => {
  const unacked: StopStatus = { state: 'unacknowledged', mode: 'stop' };
  const noAnswer = stopBannerIcon(unacked);
  expect(stopBannerIcon({ state: 'unacknowledged', mode: 'interrupt' }).innerHTML).toBe(noAnswer.innerHTML);

  const stoppedOk = stopBannerIcon({ state: 'acknowledged', mode: 'stop', result: 'stopped' });
  const interruptedOk = stopBannerIcon({ state: 'acknowledged', mode: 'stop', result: 'interrupted' });
  expect(interruptedOk.innerHTML).toBe(stoppedOk.innerHTML);

  const failed = stopBannerIcon({ state: 'acknowledged', mode: 'stop', result: 'failed' });
  const pending = stopBannerIcon({ state: 'pending', mode: 'stop' });
  const notFound = stopBannerIcon({ state: 'acknowledged', mode: 'stop', result: 'not-found' });
  expect(pending.innerHTML).toBe(notFound.innerHTML);

  // One warning icon for a refusal and for no answer: the message has one icon.
  expect(noAnswer.innerHTML).toBe(failed.innerHTML);
  const distinct = [noAnswer.innerHTML, stoppedOk.innerHTML, pending.innerHTML];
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


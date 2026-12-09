// Settings must track weekly session limits for both harnesses.
// Settings requests weekly limits on open and through Check again.
import { test, expect } from 'vitest';
import { initialLimits, limitsAnswered, limitsAsked, limitsUnanswered } from '../../src/model/limits.js';
import { apply, initialState } from '../../src/model/app-model.js';

const reading = {
  claude: { weekly: { pct: 86, resets_at_ms: 2 }, checked_at_ms: 1_000 },
  codex: { error: "Codex isn't installed.", checked_at_ms: 1_200 },
};

test('nothing is shown until something was asked', () => {
  expect(initialLimits.view).toBeUndefined();
});

test('asking shows checking, and drops any earlier number rather than presenting it as current', () => {
  const answered = limitsAnswered(limitsAsked(initialLimits).state, reading).state;
  expect(answered.view?.state).toBe('answered');
  expect(limitsAsked(answered).state.view).toEqual({ state: 'checking' });
});

test('an answer is drawn as it arrived, dated by the older of the two checks', () => {
  const s = limitsAnswered(limitsAsked(initialLimits).state, reading).state;
  expect(s.view).toEqual({ state: 'answered', at: 1_000, claude: reading.claude, codex: reading.codex });
});

test('silence turns a check into "unanswered", and never replaces an answer that did land', () => {
  const waiting = limitsAsked(initialLimits).state;
  expect(limitsUnanswered(waiting).state.view).toEqual({ state: 'unanswered' });
  const answered = limitsAnswered(waiting, reading).state;
  expect(limitsUnanswered(answered).state).toBe(answered);
});

test('a late answer after the silence is still a real reading, and is shown', () => {
  const silent = limitsUnanswered(limitsAsked(initialLimits).state).state;
  expect(limitsAnswered(silent, reading).state.view?.state).toBe('answered');
});

test('the app routes both connection events to this slice', () => {
  const asked = { ...initialState, limits: limitsAsked(initialState.limits).state };
  const a = apply(asked, { kind: 'usage-limits', limits: reading });
  expect(a.state.limits.view?.state).toBe('answered');
  const b = apply(asked, { kind: 'usage-limits-unanswered' });
  expect(b.state.limits.view).toEqual({ state: 'unanswered' });
});

// A refusal supplies a reason. Render its existing sentence and cancel the
// deadline so the check cannot later be reported as unanswered.
const refusedFrame = (because: string, command = 'usage_limits') => ({
  kind: 'frame' as const,
  frame: { channel: 'control', type: 'refused', seq: 1, ts: 1_700_000_000_000, body: { command, because } },
} as never);

test('a usage_limits refusal while checking ends the check with the existing sentence, and cancels the deadline', () => {
  const asked = { ...initialState, limits: limitsAsked(initialState.limits).state };
  const r = apply(asked, refusedFrame('stale'));
  expect(r.state.limits.view).toEqual({ state: 'refused', sentence: 'Check limits was refused. It was signed too long ago. Send it again.' });
  expect(r.effects).toContainEqual({ kind: 'cancel-usage-deadline' });
  expect(r.state.refusals.refused.map((x) => x.command)).toEqual(['usage_limits']);
  // A deadline already queued when cancelled must not replace the refusal.
  expect(apply(r.state, { kind: 'usage-limits-unanswered' }).state.limits.view?.state).toBe('refused');
});

test('another command\'s refusal leaves a check in flight alone', () => {
  const asked = { ...initialState, limits: limitsAsked(initialState.limits).state };
  const r = apply(asked, refusedFrame('stale', 'stop'));
  expect(r.state.limits.view).toEqual({ state: 'checking' });
  expect(r.effects).not.toContainEqual({ kind: 'cancel-usage-deadline' });
});

// The wait ends only on a reason this build has a sentence for. A word the
// refusals table does not own, an inherited name such as `constructor`
// included, leaves the check waiting for its answer or its deadline.
// Mutation: drop the own-key guard (`const known = typeof because === 'string'`).
test('an unknown reason does not end the limits wait', () => {
  const asked = { ...initialState, limits: limitsAsked(initialState.limits).state };
  for (const because of ['constructor', 'a_reason_from_a_newer_server']) {
    const r = apply(asked, refusedFrame(because));
    expect(r.state.limits.view, because).toEqual({ state: 'checking' });
    expect(r.effects, because).not.toContainEqual({ kind: 'cancel-usage-deadline' });
  }
});

// Enumerate two enrolment attempts' shell events, echoes and deadlines.
// Outcomes may apply only to the current busy attempt, and resending while
// busy must do nothing. Effects are inspected without execution.
//
// An older unsent key permits resend attempt 2 without attempt 1 saving a
// key first. This exposes stale attempt-1 events during attempt 2 within
// four steps.
import { test, expect } from 'vitest';
import { apply, initialState, type AppEvent } from '../../src/model/app-model.js';
import { deployKeyRestored } from '../../src/model/deploy.js';
import type { AppState } from '../../src/model/types.js';
import { foldChecked, orderings } from '../helpers/orderings.js';

const OLD_KEY = { public_hex: 'aa'.repeat(32), fingerprint: 'FP-OLD', sent: false };
const NEW_PUB = 'bb'.repeat(32);
const NEW_FP = 'FP-NEW';

const RESTORED: AppState = {
  ...initialState, deploy: deployKeyRestored(initialState.deploy, OLD_KEY),
};
const START: AppState = apply(RESTORED, { kind: 'ui-deploy-enroll' }).state;

type EventNo = 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9;
const EVENTS: Record<EventNo, { label: string; event: AppEvent }> = {
  1: { label: '1 key saved (1)', event: { kind: 'enroll-key-saved', attempt: 1, publicHex: NEW_PUB, fingerprint: NEW_FP } },
  2: { label: '2 unsent (1)', event: { kind: 'enroll-unsent', attempt: 1 } },
  3: { label: '3 resend', event: { kind: 'ui-deploy-resend' } },
  4: { label: '4 sent e1 (1)', event: { kind: 'enroll-sent', attempt: 1, nonce: 'e1' } },
  5: { label: '5 sent e2 (2)', event: { kind: 'enroll-sent', attempt: 2, nonce: 'e2' } },
  6: { label: '6 echo e1', event: { kind: 'deploy-fingerprint', fingerprint: NEW_FP, nonce: 'e1' } },
  7: { label: '7 echo e2', event: { kind: 'deploy-fingerprint', fingerprint: NEW_FP, nonce: 'e2' } },
  8: { label: '8 expired (1)', event: { kind: 'enroll-expired', attempt: 1 } },
  9: { label: '9 expired (2)', event: { kind: 'enroll-expired', attempt: 2 } },
};
const NUMBERS: readonly EventNo[] = [1, 2, 3, 4, 5, 6, 7, 8, 9];
const ATTEMPT_STEPS: readonly EventNo[] = [1, 2, 4, 5, 8, 9];
const SEQUENCES = orderings(NUMBERS, 4);

/** The helper counts checked steps so an unmet event guard cannot pass without assertions. */
function everyOrdering(
  across: readonly EventNo[],
  check: (before: AppState, after: AppState, where: string, event: AppEvent, effects: readonly unknown[]) => void,
): number {
  let checked = 0;
  for (const sequence of SEQUENCES) {
    foldChecked(START, sequence.map((n) => EVENTS[n].event), (before, event, after, effects, step) => {
      if (!across.includes(sequence[step]!)) return;
      checked += 1;
      const where = `after [${sequence.slice(0, step + 1).map((n) => EVENTS[n].label).join(', ')}]`;
      check(before, after, where, event, effects);
    });
  }
  return checked;
}

test('the start is attempt 1 in flight, and the sequences are every ordering of four distinct events', () => {
  expect(START.deploy.enrollAttempt).toBe(1);
  expect(START.deploy.enrollBusy).toBe(true);
  expect(SEQUENCES).toHaveLength(9 * 8 * 7 * 6);
  expect(new Set(SEQUENCES.map((s) => s.join(','))).size).toBe(9 * 8 * 7 * 6);
});

test('E1: a step for an attempt that is not the current one leaves the ceremony alone', () => {
  let guarded = 0;
  // Require coverage of attempt 1 expiring while attempt 2 awaits its echo.
  let leftoverWhileWaiting = 0;
  everyOrdering(ATTEMPT_STEPS, (before, after, where, event, effects) => {
    const attempt = (event as { attempt: number }).attempt;
    if (attempt === before.deploy.enrollAttempt) return;
    guarded += 1;
    if (before.deploy.enrollBusy && before.deploy.pendingNonce !== null) leftoverWhileWaiting += 1;
    expect(after.deploy, where).toEqual(before.deploy);
    expect(effects, where).toEqual([]);
  });
  expect(guarded).toBeGreaterThan(0);
  expect(leftoverWhileWaiting).toBeGreaterThan(0);
});

test('E2: once an attempt has ended, a later step for it, its deadline included, changes nothing', () => {
  let afterEnd = 0;
  let expiriesAfterEnd = 0;
  everyOrdering(ATTEMPT_STEPS, (before, after, where, event, effects) => {
    if (before.deploy.enrollBusy) return;
    afterEnd += 1;
    if (event.kind === 'enroll-expired') expiriesAfterEnd += 1;
    expect(after.deploy, where).toEqual(before.deploy);
    expect(effects, where).toEqual([]);
  });
  expect(afterEnd).toBeGreaterThan(0);
  expect(expiriesAfterEnd).toBeGreaterThan(0);
});

test('E3: a resend while an attempt is in flight changes nothing and sends nothing', () => {
  let busy = 0;
  let started = 0;
  everyOrdering([3], (before, after, where, _event, effects) => {
    if (!before.deploy.enrollBusy) {
      if (after.deploy.enrollAttempt === before.deploy.enrollAttempt + 1) started += 1;
      return;
    }
    busy += 1;
    expect(after.deploy, where).toEqual(before.deploy);
    expect(effects, where).toEqual([]);
  });
  expect(busy).toBeGreaterThan(0);
  // Also require a successful resend after attempt 1 ends, so rejecting all
  // resends cannot pass.
  expect(started).toBeGreaterThan(0);
});

test('a deadline gives the outcome a refusal of the same send gives', () => {
  const sent = apply(apply(START, EVENTS[1].event).state, EVENTS[4].event);
  expect(sent.effects).toEqual([{ kind: 'expire-enroll', attempt: 1, after_ms: expect.any(Number) }]);
  const expired = apply(sent.state, { kind: 'enroll-expired', attempt: 1 }).state;
  const refused = apply(sent.state, { kind: 'deploy-enroll-unanswered', nonce: 'e1' }).state;
  expect(expired.deploy).toEqual(refused.deploy);
  expect(expired.deploy.keyStage).toBe('unsent');
  expect(expired.deploy.enrollBusy).toBe(false);
});

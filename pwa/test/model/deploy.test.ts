import { test, expect } from 'vitest';
import {
  initialDeploy, cardReceived, deployCardExpired, resultReceived, fingerprintReceived, approving, approved, pinFailed,
  deployKeyRestored, deployKeyDone, enrollUnsent, enrollUnanswered, resending, KEY_MISMATCH, enrolling, enrollProgressed, enrollKeySaved, enrollSent, enrollFailed,
  installedExpired, installedDrawn, visibleResult, INSTALLED_VISIBLE_MS, INSTALLED_SEEN_KEEP,
  initialCommitWatch, commitConnected, commitSaw, moveToCandidate, type CommitWatch, type CommitStep,
  deployDeclining, deployDeclineFailed,
} from '../../src/model/deploy.js';
import { initialState, apply } from '../../src/model/app-model.js';

function cardBody(overrides: Record<string, unknown> = {}): unknown {
  return {
    request_id: 'req-1',
    bundle_sha256: 'a'.repeat(64),
    short_hash: 'a1b2c3d4',
    serial: 3,
    targets: [{ name: 'tunel-cp', bytes: 1024 }],
    staged_at: 1_700_000_000_000,
    expires_at: 4_000_000_000_000,
    provenance: 'ci',
    ...overrides,
  };
}

test('decline waits without a result and a refusal resets only the decline', () => {
  const s = cardReceived(initialDeploy, cardBody()).state;
  const pending = deployDeclining(s);
  expect(pending.declining).toBe('req-1');
  expect(pending.card).toBe(s.card);
  expect(pending.result).toBeNull();
  expect(deployDeclining(pending)).toBe(pending);
  expect(deployDeclineFailed(pending)).toEqual(s);
  expect(deployDeclining(initialDeploy)).toBe(initialDeploy);
  const checking = approved(cardReceived(s, cardBody({ watchdog: true })).state);
  expect(deployDeclining(checking)).toBe(checking);
  expect(deployDeclining(approving(s)).declining).toBeNull();
});

test('cancel wins on both devices including checking and late approval cannot revive the card', () => {
  const s = cardReceived(initialDeploy, cardBody({ watchdog: true })).state;
  for (const device of [deployDeclining(s), approved(approving(s)), approving(s)]) {
    const ended = resultReceived(device, { request_id: 'req-1', serial: 3, outcome: 'withdrawn', message: '' }).state;
    expect(ended.card).toBeNull();
    expect(ended.result).toBeNull();
    expect(ended.checking).toBeNull();
    expect(ended.declining).toBeNull();
    expect(ended.verifying).toBe(false);
    expect(approved(ended)).toEqual(ended);
    expect(pinFailed(ended)).toEqual(ended);
    expect(resultReceived(ended, { request_id: 'req-1', serial: 3, outcome: 'refused', message: '' }).state).toBe(ended);
  }
});

test('an install that wins a declined request keeps its result after a late decline failure', () => {
  const s = deployDeclining(cardReceived(initialDeploy, cardBody({ watchdog: true })).state);
  const refused = deployDeclineFailed(s);
  expect(refused.declining).toBeNull();
  expect(refused.card).toBe(s.card);
  expect(refused.result).toBeNull();
  const installed = resultReceived(refused, { request_id: 'req-1', serial: 3, outcome: 'installed', message: '' }).state;
  expect(installed.card).toBeNull();
  expect(installed.declining).toBeNull();
  expect(deployDeclineFailed(installed)).toBe(installed);
  expect(visibleResult(installed)?.outcome).toBe('installed');
});

test('replayed withdrawal after phone reload ends the card and replacement clears decline', () => {
  const pending = deployDeclining(cardReceived(initialDeploy, cardBody()).state);
  expect(cardReceived(pending, cardBody()).state.declining).toBe('req-1');
  expect(cardReceived(pending, cardBody({ request_id: 'req-2', serial: 4 })).state.declining).toBeNull();
  const reload = cardReceived(initialDeploy, cardBody()).state;
  const ended = resultReceived(reload, { request_id: 'req-1', serial: 3, outcome: 'withdrawn', message: '' }).state;
  expect(ended.card).toBeNull();
  expect(ended.result).toBeNull();
});

test('a fresh app has no staged build, no fingerprint, and no PIN attempt in flight', () => {
  expect(initialDeploy.card).toBeNull();
  expect(initialDeploy.result).toBeNull();
  expect(initialDeploy.fingerprint).toBeNull();
  expect(initialDeploy.verifying).toBe(false);
  expect(initialDeploy.pinError).toBe(false);
  expect(initialDeploy.hasKey).toBe(false);
  expect(initialDeploy.enrollBusy).toBe(false);
  expect(initialDeploy.enrollProgress).toBeNull();
  expect(initialDeploy.enrollError).toBeNull();
  expect(initialDeploy.pendingNonce).toBeNull();
  expect(initialDeploy.checking).toBeNull();
});

test('a valid deploy_card is applied and asks for its own expiry timer', () => {
  const r = cardReceived(initialDeploy, cardBody());
  expect(r.ok).toBe(true);
  expect(r.effects).toEqual([{ kind: 'expire-deploy-card', request_id: 'req-1', lifetime_ms: 4_000_000_000_000 - 1_700_000_000_000 }]);
  expect(r.state.card).toEqual({
    request_id: 'req-1', bundle_sha256: 'a'.repeat(64), short_hash: 'a1b2c3d4', serial: 3,
    targets: [{ name: 'tunel-cp', bytes: 1024 }], staged_at: 1_700_000_000_000, expires_at: 4_000_000_000_000,
    provenance: 'ci',
  });
});

// Preserve reference identity on parse failure, as for activity and notify
// snapshots.
// Mutation: return `{ state: { ...s, card: null }, ... }` instead of `s`
// itself on the failure path — this test still passes on `toEqual` alone,
// which is why it asserts `toBe` (reference identity).
test('an unreadable card is refused, not partly applied, and preserves the slice by reference', () => {
  const r = cardReceived(initialDeploy, { request_id: 'req-1' });
  expect(r.ok).toBe(false);
  expect(r.state).toBe(initialDeploy);
  expect(r.effects).toEqual([{ kind: 'report-error', message: expect.stringContaining('a staged build could not be read') }]);
});

// Mutation: drop the `isNewRequest` reset in `cardReceived` — this test then
// finds `pinError`/`result` still set from the superseded request and fails.
test('a new staging attempt clears the previous one\'s settled result and PIN error', () => {
  let s = cardReceived(initialDeploy, cardBody()).state;
  s = resultReceived(s, { request_id: 'req-1', serial: 3, outcome: 'refused', message: 'no' }).state;
  s = pinFailed(s);
  expect(s.result).not.toBeNull();
  expect(s.pinError).toBe(true);

  const r = cardReceived(s, cardBody({ request_id: 'req-2', serial: 4 }));
  expect(r.state.card?.request_id).toBe('req-2');
  expect(r.state.result).toBeNull();
  expect(r.state.pinError).toBe(false);
  expect(r.state.verifying).toBe(false);
});

// Reconnect replays the same request id and serial. It must preserve a PIN
// attempt already in progress. This case does not independently test the
// serial comparison because both identifiers are unchanged.
// Mutation: key the "is this new" check on `request_id` alone, dropping
// `serial` — a card resent with the identical serial (as a genuine replay
// always is) still passes, so this only catches a broader mistake, but it
// pins the field the reset actually keys on.
test('the same card redelivered does not reset a PIN attempt already in flight', () => {
  let s = cardReceived(initialDeploy, cardBody()).state;
  s = approving(s);
  const r = cardReceived(s, cardBody());
  expect(r.state.verifying).toBe(true);
});

test('a deploy_result answering the card on screen settles it and clears verifying', () => {
  let s = cardReceived(initialDeploy, cardBody()).state;
  s = approving(s);
  const r = resultReceived(s, { request_id: 'req-1', serial: 3, outcome: 'installed', message: 'ok' });
  expect(r.ok).toBe(true);
  expect(r.state.result).toEqual({ request_id: 'req-1', serial: 3, outcome: 'installed', message: 'ok' });
  expect(r.state.verifying).toBe(false);
});

// Removing the mismatched-request serial guard in `resultReceived` would
// overwrite the displayed request. The card is serial 3, the result serial 2.
test('a deploy_result for an older request than the one shown is dropped', () => {
  const s = cardReceived(initialDeploy, cardBody()).state;
  const r = resultReceived(s, { request_id: 'some-other-request', serial: 2, outcome: 'installed', message: '' });
  expect(r.ok).toBe(true);
  expect(r.state.result).toBeNull();
  expect(r.state.card?.request_id).toBe('req-1');
});

// Another device can install a newer build after this card expires or is
// cancelled. Keep its result as a status line and remove the superseded card.
// Mutation: drop the supersede branch (always drop a mismatched result) — `result` stays
// null and the card stays.
test('a deploy_result for another request at the card\'s serial or later supersedes the card', () => {
  for (const serial of [3, 4]) {
    let s = cardReceived(initialDeploy, cardBody({ watchdog: true })).state;
    s = pinFailed(s);
    const r = resultReceived(s, { request_id: 'req-2', serial, outcome: 'installed', message: '' });
    expect(r.ok).toBe(true);
    expect(r.state.card).toBeNull();
    expect(r.state.result).toEqual(expect.objectContaining({ request_id: 'req-2', serial, outcome: 'installed' }));
    expect(r.state.pinError).toBe(false);
    expect(r.state.checking).toBeNull();
  }
});

// Keep `outstanding_rollback_failure` when superseding a card so the status
// line can warn about the failed restore. Dropping the result loses the flag.
// Mutation: drop the supersede branch (always drop a mismatched result) —
// the result, including `outstanding_rollback_failure`, is dropped.
test('a superseding result keeps outstanding_rollback_failure', () => {
  const s = cardReceived(initialDeploy, cardBody()).state;
  const r = resultReceived(s, {
    request_id: 'req-2', serial: 4, outcome: 'rolled_back', message: '', reason: 'no_device_reached',
    outstanding_rollback_failure: true,
  });
  expect(r.state.card).toBeNull();
  expect(r.state.result?.outstanding_rollback_failure).toBe(true);
});

// Mutation: have `approved` leave `checking` null — the first expectation fails. Mutation: leave
// `checking` set in `resultReceived` — the last one fails.
test('an approval on a watchdog card holds checking until its result arrives', () => {
  let s = cardReceived(initialDeploy, cardBody({ watchdog: true })).state;
  s = approved(approving(s));
  expect(s.checking).toBe('req-1');
  s = cardReceived(s, cardBody({ watchdog: true })).state;
  expect(s.checking).toBe('req-1');
  s = resultReceived(s, { request_id: 'req-0', serial: 2, outcome: 'installed', message: '' }).state;
  expect(s.checking).toBe('req-1');
  s = resultReceived(s, {
    request_id: 'req-1', serial: 3, outcome: 'awaiting_commit', message: '', candidate_build: 'tunel-shell-b',
  }).state;
  expect(s.checking).toBeNull();
});

// An updater without a watchdog never publishes `awaiting_commit`.
// Mutation: set `checking` regardless of `watchdog` — this fails.
test('an approval on a card without watchdog holds nothing', () => {
  let s = cardReceived(initialDeploy, cardBody()).state;
  s = approved(approving(s));
  expect(s.checking).toBeNull();
});

// Mutation: drop `checking: null` from the `isNewRequest` reset — this fails.
test('a new card clears checking', () => {
  let s = cardReceived(initialDeploy, cardBody({ watchdog: true })).state;
  s = approved(s);
  s = cardReceived(s, cardBody({ request_id: 'req-2', serial: 4, watchdog: true })).state;
  expect(s.checking).toBeNull();
});

test('an unreadable deploy_result is refused, not partly applied, and preserves the slice by reference', () => {
  const s = cardReceived(initialDeploy, cardBody()).state;
  const r = resultReceived(s, { request_id: 'req-1' });
  expect(r.ok).toBe(false);
  expect(r.state).toBe(s);
  expect(r.effects).toEqual([{ kind: 'report-error', message: expect.stringContaining('a deploy result could not be read') }]);
});


// No fingerprint can match when `pendingNonce` is null. This test alone
// cannot distinguish an explicit null guard from the nonce mismatch guard,
// since `'n1' !== null` also rejects the answer.
test('a fingerprint is ignored when no attempt has sent anything yet', () => {
  const r = fingerprintReceived(initialDeploy, 'ab12cd34', 'n1');
  expect(r).toBe(initialDeploy);
});

test('a fingerprint matching the current attempt\'s own nonce is recorded', () => {
  const s = enrollSent(enrolling(initialDeploy), 'n1');
  const r = fingerprintReceived(s, 'ab12cd34', 'n1');
  expect(r.fingerprint).toBe('ab12cd34');
});

// Transport correlation in `pendingDeployEnrolls` proves only that the
// device sent a nonce. It persists after the attempt's 20s deadline and does
// not establish that the attempt is current. Applying a superseded answer
// would clear `enrollBusy` during the second key generation, allowing a third
// attempt to start concurrently.
// Mutation: drop the nonce check entirely (`fingerprintReceived` applies
// unconditionally, as it did before this fix) — the second attempt's own
// `enrollBusy`/`fingerprint`/`pendingNonce` are then overwritten by the
// first attempt's stale answer and every assertion below fails.
test('a fingerprint answering a superseded attempt does not touch a later one', () => {
  let s = enrollSent(enrolling(initialDeploy), 'n1');
  s = enrollFailed(s, 'no answer from the server yet');
  s = enrollSent(enrolling(s), 'n2');

  const r = fingerprintReceived(s, 'stale-fingerprint-for-attempt-1', 'n1');
  expect(r).toBe(s);
  expect(r.enrollBusy).toBe(true);
  expect(r.pendingNonce).toBe('n2');
  expect(r.fingerprint).toBeNull();
});

// An accepted fingerprint must not appear beside a stale enrolment error.
// Seed the error directly after `enrolling`, which also clears it, so this
// test detects removal of `enrollError: null` from `fingerprintReceived`
// rather than passing because an earlier reducer already cleared the field.
// An earlier version of this test went through `enrolling` first and did not
// catch dropping this line at all, since the error was already `null` by the
// time `fingerprintReceived` ran.
// Mutation: drop `enrollError: null` from `fingerprintReceived`'s success
// path — the second assertion fails.
test('a fingerprint answering the current attempt clears a stale error directly', () => {
  const s = { ...enrollSent(enrolling(initialDeploy), 'n1'), enrollError: 'a leftover message' };
  const r = fingerprintReceived(s, 'ab12cd34', 'n1');
  expect(r.fingerprint).toBe('ab12cd34');
  expect(r.enrollError).toBeNull();
});

test('submitting a PIN marks the attempt in flight and clears a previous error', () => {
  const s = pinFailed(initialDeploy);
  const r = approving(s);
  expect(r.verifying).toBe(true);
  expect(r.pinError).toBe(false);
});

test('a successful approval retires the in-flight and error state', () => {
  const s = approving(cardReceived(initialDeploy, cardBody()).state);
  const r = approved(s);
  expect(r.verifying).toBe(false);
  expect(r.pinError).toBe(false);
});

test('a failed PIN unwrap retires in-flight and raises the error, without touching the server', () => {
  const s = approving(cardReceived(initialDeploy, cardBody()).state);
  const r = pinFailed(s);
  expect(r.verifying).toBe(false);
  expect(r.pinError).toBe(true);
});

// Startup storage reads can settle during enrolment.
// Mutation: have `deployKeyRestored` also clear `enrollBusy`
// or `enrollProgress`; the second test fails.
test('reading storage at startup records whether a key is already there', () => {
  expect(deployKeyRestored(initialDeploy, {}).hasKey).toBe(true);
  expect(deployKeyRestored(initialDeploy, null).hasKey).toBe(false);
});

test('deployKeyRestored does not disturb an enrolment already in progress', () => {
  const s = enrollProgressed(enrolling(initialDeploy), 0.4);
  for (const stored of [null, {}]) {
    const r = deployKeyRestored(s, stored);
    expect(r.enrollBusy).toBe(true);
    expect(r.enrollProgress).toBe(0.4);
  }
});

// Mutation: drop the `fingerprint: null` / `enrollError: null` reset from
// `enrolling` — the second and third assertions below fail because the old
// ceremony's leftovers are still on the slice.
test('submitting a PIN starts a fresh ceremony and clears the previous one\'s leftovers', () => {
  let s = enrollFailed(initialDeploy, 'no answer');
  s = fingerprintReceived(enrollSent(s, 'n0'), 'deadbeef', 'n0');
  expect(s.enrollError).toBeNull(); // The accepted fingerprint clears the error set by `enrollFailed`.
  expect(s.fingerprint).toBe('deadbeef');

  const r = enrolling(s);
  expect(r.enrollBusy).toBe(true);
  expect(r.enrollProgress).toBe(0);
  expect(r.enrollError).toBeNull();
  expect(r.fingerprint).toBeNull();
  expect(r.pendingNonce).toBeNull();
});

test('progress ticks are recorded as they arrive', () => {
  const s = enrolling(initialDeploy);
  const r = enrollProgressed(s, 0.73);
  expect(r.enrollProgress).toBe(0.73);
  expect(r.enrollBusy).toBe(true);
});

// The key exists in local storage before sending. Keep saving and sending
// as separate transitions so a send failure cannot report the device as
// keyless. Moving the `hasKey` assignment from `enrollKeySaved` into
// `enrollSent` would fail this saving-only test. The failed-send test also
// checks that `enrollFailed` preserves `hasKey` without calling `enrollSent`.
test('saving the key marks it held, independent of whether it is ever sent', () => {
  const s = enrollProgressed(enrolling(initialDeploy), 1);
  const r = enrollKeySaved(s);
  expect(r.hasKey).toBe(true);
  expect(r.enrollBusy).toBe(true);
  expect(r.enrollProgress).toBe(1);
});

// Sending records the pending nonce but must not change `hasKey`: saving
// establishes storage presence independently of network success.
test('sending the enrolment moves past the progress phase and records the nonce', () => {
  const s = enrollKeySaved(enrollProgressed(enrolling(initialDeploy), 1));
  const r = enrollSent(s, 'n7');
  expect(r.enrollBusy).toBe(true);
  expect(r.enrollProgress).toBeNull();
  expect(r.pendingNonce).toBe('n7');
});

// A throwing send must not erase the saved key's presence. Clearing
// `hasKey` in `enrollFailed` would wrongly report that no key was created.
test('a send failure after the key is saved leaves hasKey true', () => {
  const s = enrollKeySaved(enrolling(initialDeploy));
  const r = enrollFailed(s, 'there is no connection to send it');
  expect(r.hasKey).toBe(true);
  expect(r.enrollBusy).toBe(false);
  expect(r.enrollError).toBe('there is no connection to send it');
});

// Wrapping failure or timeout ends busy/progress state and clears the nonce
// so a late answer cannot settle a later attempt. Preserve `hasKey` for a key
// that existed before this failure.
// Mutation: have `enrollFailed` also clear `hasKey` — a device that
// already had a key before this failed attempt would then wrongly read as
// keyless, and the third assertion fails.
test('a local failure retires the busy state, raises an error, leaves hasKey alone, and clears the nonce', () => {
  let s = deployKeyRestored(enrollProgressed(enrolling(initialDeploy), 0.5), {});
  s = enrollSent(s, 'n9');
  const r = enrollFailed(s, 'no answer from the server yet');
  expect(r.enrollBusy).toBe(false);
  expect(r.enrollProgress).toBeNull();
  expect(r.hasKey).toBe(true);
  expect(r.enrollError).toBe('no answer from the server yet');
  expect(r.pendingNonce).toBeNull();
});


// Reload onto a new build commonly replays a result without its consumed
// card.
// Mutation: restore the `!s.card ||` drop in `resultReceived` —
// `result` stays null.
test('a deploy_result with no card held is kept, not dropped', () => {
  const r = resultReceived(initialDeploy, {
    request_id: 'req-1', serial: 3, outcome: 'awaiting_commit', message: '', candidate_build: 'tunel-shell-bbbbbbbbbbbb',
  });
  expect(r.ok).toBe(true);
  expect(r.state.result).toEqual(expect.objectContaining({ request_id: 'req-1', outcome: 'awaiting_commit' }));
});

const OURS = 'tunel-shell-aaaaaaaaaaaa';
const THEIRS = 'tunel-shell-bbbbbbbbbbbb';

function result(outcome: string, build?: string, requestId = 'req-1') {
  return {
    channel: 'update', type: 'deploy_result',
    body: { request_id: requestId, serial: 3, outcome, message: '', ...(build ? { candidate_build: build } : {}) },
  };
}
const MODELS = { channel: 'control', type: 'models', body: { models: [] } };

function run(frames: { channel: string; type: string; body: unknown }[], build = OURS, from: CommitWatch = commitConnected(initialCommitWatch)) {
  let w = from;
  const steps: CommitStep[] = [];
  for (const f of frames) {
    const t = commitSaw(w, f, build);
    w = t.watch;
    steps.push(...t.steps);
  }
  return { watch: w, steps };
}

// Mutation: drop the `models` condition — the first `toEqual([])` fails.
// Mutation: drop the build comparison — the mismatched case sends a commit.
test('a commit is sent once awaiting, models and a matching build all hold, in either order', () => {
  expect(run([result('awaiting_commit', OURS)]).steps).toEqual([]);
  expect(run([MODELS]).steps).toEqual([]);
  const send = [{ kind: 'send-deploy-commit', request_id: 'req-1' }];
  expect(run([result('awaiting_commit', OURS), MODELS]).steps).toEqual(send);
  expect(run([MODELS, result('awaiting_commit', OURS)]).steps).toEqual(send);
});

// Mutation: drop the `committed` flag —
// the second models frame sends a second commit.
test('a commit is sent at most once per connection', () => {
  const { steps } = run([result('awaiting_commit', OURS), MODELS, MODELS, result('awaiting_commit', OURS), MODELS]);
  expect(steps).toEqual([{ kind: 'send-deploy-commit', request_id: 'req-1' }]);
});

// A commit can be lost with the link, and the updater accepts repeats.
// Reconnect must require fresh awaiting and models frames before resending.
// Mutation: have `commitConnected` keep `committed`
// — the second connection sends nothing.
test('a new connection forgets everything and commits again when the request is still awaiting', () => {
  const first = run([result('awaiting_commit', OURS), MODELS]);
  const fresh = commitConnected(first.watch);
  expect(run([MODELS], OURS, fresh).steps).toEqual([]);
  expect(run([result('awaiting_commit', OURS), MODELS], OURS, fresh).steps)
    .toEqual([{ kind: 'send-deploy-commit', request_id: 'req-1' }]);
});

// Mutation: leave `awaiting` set on a settled result — the
// models frame sends a commit for a request no longer waiting.
test('a settled result ends the wait', () => {
  for (const outcome of ['installed', 'rolled_back', 'rollback_failed']) {
    expect(run([result('awaiting_commit', OURS), result(outcome, OURS), MODELS]).steps).toEqual([]);
  }
});

test('awaiting with no candidate build does nothing', () => {
  expect(run([result('awaiting_commit'), MODELS]).steps).toEqual([]);
});

// Mutation: emit the step on every
// awaiting frame — the replayed one adds a second.
test('an old build never commits and asks once to move to the candidate', () => {
  const { steps } = run([result('awaiting_commit', THEIRS), MODELS, result('awaiting_commit', THEIRS), MODELS], OURS);
  expect(steps).toEqual([{ kind: 'load-candidate', build: THEIRS }]);
});

// Commit state is not persisted in browser storage. A fresh page
// reconstructs it from replay starting at `initialCommitWatch`.
test('after a reload the same replay commits again from nothing', () => {
  const replay = [result('awaiting_commit', OURS), MODELS];
  expect(run(replay, OURS, commitConnected(initialCommitWatch)).steps)
    .toEqual([{ kind: 'send-deploy-commit', request_id: 'req-1' }]);
});

function fakeEnv(opts: { controller: boolean; updateFails?: boolean; reloadedFor?: string | null }) {
  const calls: string[] = [];
  let marker = opts.reloadedFor ?? null;
  return {
    calls,
    env: {
      hasController: () => opts.controller,
      update: async () => { calls.push('update'); if (opts.updateFails) throw new Error('no'); },
      reload: () => { calls.push('reload'); },
      reloadedFor: () => marker,
      markReloaded: (b: string) => { marker = b; calls.push(`mark:${b}`); },
    },
  };
}

// A controlled page updates the worker, whose controllerchange reloads the
// page. Without a controller, reload directly. Neither path sends a commit.
// Mutation: swap the two branches — both
// expectations fail.
test('moving to the candidate updates the worker when there is a controller, and reloads when there is none', async () => {
  const withWorker = fakeEnv({ controller: true });
  await moveToCandidate(THEIRS, withWorker.env);
  expect(withWorker.calls).toEqual(['update']);
  const without = fakeEnv({ controller: false });
  await moveToCandidate(THEIRS, without.env);
  expect(without.calls).toEqual([`mark:${THEIRS}`, 'reload']);
});

// Mark each candidate before reload to prevent a loop if the page remains
// on the old build. Another candidate may reload again.
// Mutation: drop the marker check —
// the second call reloads again.
test('a reload happens at most once per candidate build', async () => {
  const again = fakeEnv({ controller: false, reloadedFor: THEIRS });
  await moveToCandidate(THEIRS, again.env);
  expect(again.calls).toEqual([]);
  const next = fakeEnv({ controller: false, reloadedFor: THEIRS });
  await moveToCandidate('tunel-shell-cccccccccccc', next.env);
  expect(next.calls).toEqual(['mark:tunel-shell-cccccccccccc', 'reload']);
});

test('a worker update that fails falls back to the guarded reload', async () => {
  const failing = fakeEnv({ controller: true, updateFails: true });
  await moveToCandidate(THEIRS, failing.env);
  expect(failing.calls).toEqual(['update', `mark:${THEIRS}`, 'reload']);
});

/* Start installed-result expiry and persistence only when the shell reports
 * the line drawn, not on receipt. Remembering drawn ids prevents repeat
 * display after reload or reconnect. */

const installedBody = (id: string): unknown => ({ request_id: id, serial: 3, outcome: 'installed', message: '' });

function shown(id: string, from = initialDeploy) {
  const arrived = resultReceived(from, installedBody(id));
  return { arrived, drawn: installedDrawn(arrived.state) };
}

test('an arriving installed result is drawable but starts no clock and remembers nothing', () => {
  const r = resultReceived(initialDeploy, installedBody('req-1'));
  expect(r.effects).toEqual([]);
  expect(visibleResult(r.state)?.outcome).toBe('installed');
  expect(r.state.installedSeen).toEqual([]);
});

test('drawn, it is remembered and put away by the timer it asks for', () => {
  const { drawn } = shown('req-1');
  expect(drawn.effects).toEqual([
    { kind: 'remember-installed', ids: ['req-1'] },
    { kind: 'expire-installed', request_id: 'req-1', after_ms: INSTALLED_VISIBLE_MS },
  ]);
  expect(INSTALLED_VISIBLE_MS).toBe(5000);
  expect(visibleResult(drawn.state)?.outcome).toBe('installed');
  const gone = installedExpired(drawn.state, 'req-1');
  expect(visibleResult(gone)).toBeNull();
  expect(gone.result?.outcome).toBe('installed');
});

test('reporting drawn twice starts one clock', () => {
  const { drawn } = shown('req-1');
  expect(installedDrawn(drawn.state).effects).toEqual([]);
});

test('a timer for another request leaves the showing result alone', () => {
  const { drawn } = shown('req-1');
  expect(visibleResult(installedExpired(drawn.state, 'req-0'))?.request_id).toBe('req-1');
});

test('a replay of the installed result before or inside its window changes nothing', () => {
  const { arrived, drawn } = shown('req-1');
  expect(installedDrawn(resultReceived(arrived.state, installedBody('req-1')).state).effects).toHaveLength(2);
  const again = resultReceived(drawn.state, installedBody('req-1'));
  expect(again.effects).toEqual([]);
  expect(visibleResult(again.state)).not.toBeNull();
});

test('a result already seen by this device, before a reload, is never drawn', () => {
  const r = resultReceived({ ...initialDeploy, installedSeen: ['req-1'] }, installedBody('req-1'));
  expect(visibleResult(r.state)).toBeNull();
  expect(installedDrawn(r.state).effects).toEqual([]);
  const { drawn } = shown('req-2');
  const later = resultReceived(installedExpired(drawn.state, 'req-2'), installedBody('req-2'));
  expect(visibleResult(later.state)).toBeNull();
  expect(installedDrawn(later.state).effects).toEqual([]);
});

test('red and yellow results never expire and are not remembered', () => {
  for (const outcome of ['refused', 'rolled_back', 'rollback_failed', 'awaiting_commit']) {
    // A refusal is kept only beside the card it answers.
    const from = outcome === 'refused' ? cardReceived(initialDeploy, cardBody()).state : initialDeploy;
    const r = resultReceived(from, { request_id: 'req-1', serial: 3, outcome, message: '' });
    expect(installedDrawn(r.state).effects).toEqual([]);
    expect(visibleResult(installedExpired(r.state, 'req-1'))?.outcome).toBe(outcome);
  }
});

test('only the most recent request ids are remembered', () => {
  let s = initialDeploy;
  let last: string[] = [];
  for (let i = 0; i < INSTALLED_SEEN_KEEP + 3; i++) {
    const { drawn } = shown(`req-${i}`, s);
    s = drawn.state;
    last = [...(drawn.effects[0] as unknown as { ids: string[] }).ids];
  }
  expect(last).toHaveLength(INSTALLED_SEEN_KEEP);
  expect(last[last.length - 1]).toBe(`req-${INSTALLED_SEEN_KEEP + 2}`);
});


const PUB = 'ab'.repeat(32);
const OWN = { publicHex: PUB, fingerprint: '0a1b2c3d' };

function waitingOnEcho() {
  return enrollSent(enrollKeySaved(enrolling(initialDeploy), OWN), 'n1');
}

// Mutation: drop the `fingerprint !== s.ownFingerprint` branch; the echo is
// shown and the stage reads unconfirmed.
test('an echo that differs from the own fingerprint is K6 and is never kept', () => {
  const r = fingerprintReceived(waitingOnEcho(), 'feedf00d', 'n1');
  expect(r.fingerprint).toBeNull();
  expect(JSON.stringify(r)).not.toContain('feedf00d');
  expect(r.enrollError).toBe(KEY_MISMATCH);
  expect(r.enrollBusy).toBe(false);
  expect(r.keyStage).toBe('none');
  // Clear the model's key together with storage (via `forget-deploy-key`) so
  // the interface cannot offer to resend the mismatched key.
  expect(r.keyPublicHex).toBeNull();
  expect(r.ownFingerprint).toBeNull();
  expect(r.hasKey).toBe(false);
});

test('a matching echo shows the own fingerprint and moves to unconfirmed', () => {
  const r = fingerprintReceived(waitingOnEcho(), '0a1b2c3d', 'n1');
  expect(r.fingerprint).toBe('0a1b2c3d');
  expect(r.keyStage).toBe('unconfirmed');
  expect(r.enrollBusy).toBe(false);
});

test('restoring a stored key lands on the step it reached', () => {
  expect(deployKeyRestored(initialDeploy, null)).toMatchObject({ hasKey: false, keyStage: 'none' });
  expect(deployKeyRestored(initialDeploy, {})).toMatchObject({ hasKey: true, keyStage: 'set', fingerprint: null });
  const base = { public_hex: PUB, fingerprint: '0a1b2c3d' };
  expect(deployKeyRestored(initialDeploy, { ...base, sent: false, done: false }))
    .toMatchObject({ keyStage: 'unsent', fingerprint: null, keyPublicHex: PUB });
  expect(deployKeyRestored(initialDeploy, { ...base, sent: true, done: false }))
    .toMatchObject({ keyStage: 'unconfirmed', fingerprint: '0a1b2c3d' });
  expect(deployKeyRestored(initialDeploy, { ...base, sent: true, done: true }))
    .toMatchObject({ keyStage: 'set', fingerprint: null });
});

test('a silence or a failed send leaves the saved key unsent, with no error', () => {
  const r = enrollUnsent(waitingOnEcho());
  expect(r).toMatchObject({ enrollBusy: false, enrollError: null, pendingNonce: null, keyStage: 'unsent' });
  expect(fingerprintReceived(r, '0a1b2c3d', 'n1')).toBe(r);
});

test('resending and Done', () => {
  const unsent = deployKeyRestored(initialDeploy, { public_hex: PUB, fingerprint: '0a1b2c3d', sent: false });
  const busy = resending(unsent);
  expect(busy).toMatchObject({ enrollBusy: true, enrollResend: true, enrollProgress: null, keyPublicHex: PUB });
  // Creating a new key after a resend must restore generation progress.
  expect(enrolling(busy).enrollResend).toBe(false);
  const shown = fingerprintReceived(enrollSent(busy, 'n2'), '0a1b2c3d', 'n2');
  expect(deployKeyDone(shown)).toMatchObject({ keyStage: 'set', fingerprint: null });
});

// Returning `s` unchanged from `deployCardExpired` must fail here.
test('the expiry timer removes the card and draws nothing in its place', () => {
  const s = cardReceived(initialDeploy, cardBody()).state;
  const e = deployCardExpired(s, 'req-1');
  expect(e.card).toBeNull();
  expect(e.result).toBeNull();
  expect(deployCardExpired(s, 'another')).toBe(s);
});

test('the expiry timer leaves a card this device has approved', () => {
  let s = cardReceived(initialDeploy, cardBody({ watchdog: true })).state;
  s = approved(approving(s));
  expect(deployCardExpired(s, 'req-1').card?.request_id).toBe('req-1');
});

// Dropping the `withdrawn` branch would replace the card with a status
// line, although cancellation must remove the card without replacement.
test('a withdrawn result removes its own card and is never drawn', () => {
  const s = cardReceived(initialDeploy, cardBody()).state;
  const r = resultReceived(s, { request_id: 'req-1', serial: 3, outcome: 'withdrawn', message: '' });
  expect(r.state.card).toBeNull();
  expect(r.state.result).toBeNull();
});

test('a withdrawn result for another request, or for none, changes nothing', () => {
  const s = cardReceived(initialDeploy, cardBody()).state;
  expect(resultReceived(s, { request_id: 'other', serial: 9, outcome: 'withdrawn', message: '' }).state).toBe(s);
  expect(resultReceived(initialDeploy, { request_id: 'req-1', serial: 3, outcome: 'withdrawn', message: '' }).state).toBe(initialDeploy);
});

// Mutation: drop the matching guard in `deployCardExpired` and the test for it fails.
test('the expiry clock leaves a card alone while a PIN is being checked, and takes it if the attempt fails', () => {
  let s = approving(cardReceived(initialDeploy, cardBody()).state);
  s = deployCardExpired(s, 'req-1');
  expect(s.card?.request_id).toBe('req-1');
  expect(pinFailed(s).card).toBeNull();
  const live = pinFailed(approving(cardReceived(initialDeploy, cardBody()).state));
  expect(live.card?.request_id).toBe('req-1');
  expect(live.pinError).toBe(true);
});

test('the expiry clock leaves an approved card alone, with or without a watchdog', () => {
  for (const watchdog of [false, true]) {
    const s = approved(approving(cardReceived(initialDeploy, cardBody({ watchdog })).state));
    expect(deployCardExpired(s, 'req-1').card?.request_id).toBe('req-1');
  }
});

test('the expiry clock leaves a card alone while its install is awaiting a commit', () => {
  let s = cardReceived(initialDeploy, cardBody({ watchdog: true })).state;
  s = resultReceived(s, { request_id: 'req-1', serial: 3, outcome: 'awaiting_commit', message: '', candidate_build: 'b' }).state;
  expect(deployCardExpired(s, 'req-1')).toBe(s);
});

test('an unacted card does leave when its clock runs out', () => {
  const s = cardReceived(initialDeploy, cardBody()).state;
  expect(deployCardExpired(s, 'req-1').card).toBeNull();
});

// Treat enrolment refusal like its fingerprint deadline, but only for the
// currently pending nonce.
test('an unanswered enrolment gives what its deadline gives', () => {
  const key = { publicHex: 'ab'.repeat(32), fingerprint: 'f1' };
  const waiting = enrollSent(enrollKeySaved(enrolling(initialDeploy), key), 'n1');
  expect(enrollUnanswered(waiting, 'n1')).toEqual(enrollUnsent(waiting));
  expect(enrollUnanswered(waiting, 'n1').keyStage).toBe('unsent');
  expect(enrollUnanswered(waiting, 'n2')).toBe(waiting);
  const gaveUp = enrollFailed(waiting, 'gave up');
  expect(enrollUnanswered({ ...gaveUp, pendingNonce: 'n1' }, 'n1')).toEqual({ ...gaveUp, pendingNonce: 'n1' });
  const notBusy = { ...waiting, enrollBusy: false };
  expect(enrollUnanswered(notBusy, 'n1')).toBe(notBusy);
});

test('the connection saying an enrolment went unanswered reaches the deploy state', () => {
  const key = { publicHex: 'ab'.repeat(32), fingerprint: 'f1' };
  const deploy = enrollSent(enrollKeySaved(enrolling(initialDeploy), key), 'n1');
  const s = { ...initialState, deploy };
  const next = apply(s, { kind: 'deploy-enroll-unanswered', nonce: 'n1' });
  expect(next.state.deploy).toEqual(enrollUnsent(deploy));
  expect(next.effects).toEqual([]);
  expect(apply(s, { kind: 'deploy-enroll-unanswered', nonce: 'n2' }).state.deploy).toBe(deploy);
});

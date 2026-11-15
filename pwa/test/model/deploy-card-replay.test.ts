// @vitest-environment jsdom
// An installed deploy's card came back, a refused re-approval kept it, and the
// refusal line was replayed on every open. The operator's words:
// "I approved the deployment. But another one (or the same one) appeared. I
// approved that one as well, but it said “Refused. This request was already
// approved once. An approval is single-use.” I force closed the app because
// that card was not leaving. I opened it again and the card was gone but the
// message in grey remains."
//
// The condition: the deploy carried the build the phone was already running,
// so the app confirmed without reloading and its card stayed in memory.
import { test, expect, vi } from 'vitest';
import {
  initialDeploy, cardReceived, resultReceived, approving, approved, installedDrawn, installedExpired,
  visibleResult, deployCardExpired, commitSaw, initialCommitWatch, type DeployState,
} from '../../src/model/deploy.js';
import { renderDeployCard, renderDeployStatus } from '../../src/views/deploy.js';

const BUILD = 'tunel-shell-4c6e090737cd';
const REQ = '7bb47a4fda47a7b0f80d617500a9476e';
const card = {
  request_id: REQ, bundle_sha256: 'a'.repeat(64), short_hash: 'aaaaaaaa', serial: 62,
  targets: [{ name: 'tunel-cp', bytes: 1 }], staged_at: 1_000, expires_at: 4_000_000_000_000,
  provenance: 'x', watchdog: true,
};
const awaiting = { request_id: REQ, serial: 62, outcome: 'awaiting_commit', message: '', candidate_build: BUILD };
const installed = { request_id: REQ, serial: 62, outcome: 'installed', message: 'installed' };
const refused = { request_id: REQ, serial: 62, outcome: 'refused', message: 'This request was already approved once. An approval is single-use.' };
const busy = { request_id: REQ, serial: 62, outcome: 'refused', message: 'The previous update is still being checked.' };
const h = { onDeployApprove: vi.fn() } as never;

// Mutation: in `resultReceived`, keep the card for an `installed` result of its
// own request (empty `SETTLES_REQUEST`); the card comes back with its slide.
test('an installed request leaves its card, and the line is drawn alone', () => {
  let s = cardReceived(initialDeploy, card).state;
  s = approved(approving(s));
  // The restarted tunneld's ring, asked from 0 on the reconnect.
  s = resultReceived(s, awaiting).state;
  expect(s.card?.request_id).toBe(REQ);
  // The phone already runs the candidate build: it confirms without a reload.
  const w = commitSaw(initialCommitWatch, { channel: 'control', type: 'models' }, BUILD).watch;
  const steps = commitSaw(w, { channel: 'update', type: 'deploy_result', body: awaiting }, BUILD).steps;
  expect(steps.map((x) => x.kind)).toEqual(['send-deploy-commit']);
  s = resultReceived(s, installed).state;
  expect(s.card).toBeNull();
  expect(s.approvedRequest).toBeNull();
  // The green line is the status line, as for a device connecting later.
  const line = renderDeployStatus(visibleResult(s)! as never)!;
  expect(line.querySelector('[data-deploy-result="installed"]')).not.toBeNull();
  s = installedExpired(installedDrawn(s).state, REQ);
  expect(visibleResult(s)).toBeNull();
  expect(s.card).toBeNull();
  // The same for the other outcomes that end a request.
  for (const outcome of ['rolled_back', 'rollback_failed']) {
    let t = approved(approving(cardReceived(initialDeploy, card).state));
    t = resultReceived(t, { ...installed, outcome }).state;
    expect(t.card).toBeNull();
    expect(visibleResult(t)?.outcome).toBe(outcome);
  }
});

// Mutation: drop `approvedRequest: null` from the refused branch; the card's
// clock is then a no-op and the card stays for ever.
test('a refused approval lets the card leave by its own clock again', () => {
  let s = approved(approving(cardReceived(initialDeploy, card).state));
  s = resultReceived(s, busy).state;
  // A refusal that can be retried keeps the card, with the line on it.
  expect(s.card?.request_id).toBe(REQ);
  expect(s.approvedRequest).toBeNull();
  const ctx = { result: visibleResult(s)!, verifying: false, pinError: false, checking: false, now: 2_000, previous: null };
  const el = renderDeployCard(card as never, h, ctx);
  expect(el.querySelector('[data-deploy-result="refused"]')).not.toBeNull();
  expect(deployCardExpired(s, REQ).card).toBeNull();
});

// Mutation: drop the `s.lapsed === result.request_id` branch; the clock that
// ran out during the approval is never heard again and the card stays.
// Mutation: keep `result` in that branch; a grey line with no × is left.
test('a card whose clock ran out while its approval was out leaves on the refusal', () => {
  let s = approved(approving(cardReceived(initialDeploy, card).state));
  s = deployCardExpired(s, REQ);
  expect(s.card?.request_id).toBe(REQ);
  s = resultReceived(s, refused).state;
  // The card simply leaves: no card, and no grey line without a × in its place.
  expect(s.card).toBeNull();
  expect(s.result).toBeNull();
  expect(visibleResult(s)).toBeNull();
});

// Mutation: drop the guard at the top of `resultReceived` that ignores a
// refusal for a card this device does not hold; the grey line comes back.
test('a refusal replayed after a reload, or for another device, draws nothing', () => {
  // The restarted tunneld's ring: 1 awaiting, 2 installed, 3 refused, no card.
  let s: DeployState = { ...initialDeploy, installedSeen: [REQ] };
  for (const b of [awaiting, installed, refused]) s = resultReceived(s, b).state;
  expect(s.card).toBeNull();
  expect(visibleResult(s)).toBeNull();
  // A device holding another card is not told about this refusal either.
  const other = cardReceived(initialDeploy, { ...card, request_id: 'other', serial: 61 }).state;
  expect(resultReceived(other, refused).state).toBe(other);
});

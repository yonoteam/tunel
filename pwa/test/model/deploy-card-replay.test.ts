// @vitest-environment jsdom
// A deploy with an unchanged app build confirms without reloading, leaving
// the card in memory. Retaining it after install permits another approval,
// which is refused as single-use. Replaying that refusal without its card
// can then leave an undismissible status line after reload.
// After approval, a deploy card appeared again, possibly the same one. Approval was
// refused because the request had already been approved and approval is single-use.
// The card persisted until a force-close and reopen, which removed it but left the
// grey refusal line.
// Keep the installed card absent and prevent its refusal from replaying alone.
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
// own request (empty `SETTLES_REQUEST`); the card is displayed again with its
// approval slider.
test('an installed request leaves its card, and the line is drawn alone', () => {
  let s = cardReceived(initialDeploy, card).state;
  s = approved(approving(s));
  // Reconnect requests the restarted `tunneld` ring from zero.
  s = resultReceived(s, awaiting).state;
  expect(s.card?.request_id).toBe(REQ);
  // The phone already runs the candidate build: it confirms without a reload.
  const w = commitSaw(initialCommitWatch, { channel: 'control', type: 'models' }, BUILD).watch;
  const steps = commitSaw(w, { channel: 'update', type: 'deploy_result', body: awaiting }, BUILD).steps;
  expect(steps.map((x) => x.kind)).toEqual(['send-deploy-commit']);
  s = resultReceived(s, installed).state;
  expect(s.card).toBeNull();
  expect(s.approvedRequest).toBeNull();
  const line = renderDeployStatus(visibleResult(s)! as never)!;
  expect(line.querySelector('[data-deploy-result="installed"]')).not.toBeNull();
  s = installedExpired(installedDrawn(s).state, REQ);
  expect(visibleResult(s)).toBeNull();
  expect(s.card).toBeNull();
  for (const outcome of ['rolled_back', 'rollback_failed']) {
    let t = approved(approving(cardReceived(initialDeploy, card).state));
    t = resultReceived(t, { ...installed, outcome }).state;
    expect(t.card).toBeNull();
    expect(visibleResult(t)?.outcome).toBe(outcome);
  }
});

// Retaining `approvedRequest` after refusal disables card expiry forever.
test('a refused approval lets the card leave by its own clock again', () => {
  let s = approved(approving(cardReceived(initialDeploy, card).state));
  s = resultReceived(s, busy).state;
  // Retain the card for retryable refusals and show the refusal on it.
  expect(s.card?.request_id).toBe(REQ);
  expect(s.approvedRequest).toBeNull();
  const ctx = { result: visibleResult(s)!, verifying: false, pinError: false, checking: false, now: 2_000, previous: null };
  const el = renderDeployCard(card as never, h, ctx);
  expect(el.querySelector('[data-deploy-result="refused"]')).not.toBeNull();
  expect(deployCardExpired(s, REQ).card).toBeNull();
});

// Apply deferred expiry when approval is refused. Ignoring `s.lapsed`
// retains the card indefinitely. Keeping `result` leaves an undismissible line.
test('a card whose clock ran out while its approval was out leaves on the refusal', () => {
  let s = approved(approving(cardReceived(initialDeploy, card).state));
  s = deployCardExpired(s, REQ);
  expect(s.card?.request_id).toBe(REQ);
  s = resultReceived(s, refused).state;
  expect(s.card).toBeNull();
  expect(s.result).toBeNull();
  expect(visibleResult(s)).toBeNull();
});

// Accepting a refusal without its displayed card restores an undismissible
// status line on replay.
test('a refusal replayed after a reload, or for another device, draws nothing', () => {
  // Replay after restart can include awaiting, installed and refused results
  // without a card.
  let s: DeployState = { ...initialDeploy, installedSeen: [REQ] };
  for (const b of [awaiting, installed, refused]) s = resultReceived(s, b).state;
  expect(s.card).toBeNull();
  expect(visibleResult(s)).toBeNull();
  const other = cardReceived(initialDeploy, { ...card, request_id: 'other', serial: 61 }).state;
  expect(resultReceived(other, refused).state).toBe(other);
});

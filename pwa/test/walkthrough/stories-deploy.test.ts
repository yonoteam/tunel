// @vitest-environment jsdom
//
// Exercise real sockets, NDJSON card protocol and Ed25519 verification
// through real daemons and `fixtures/fake-updater.mjs`, without root changes
// or desk trust setup. The fixture header describes the protocol substitutions.
//
// Stage before opening in `deploy-from-bed` to exercise `update` backlog.
// Publishing only after subscription cannot detect loss of cards offered
// while the phone is closed. Keep this file separate for vitest concurrency.
import { test, expect } from 'vitest';
import net from 'node:net';
import path from 'node:path';
import { readFileSync } from 'node:fs';
import { binariesBuilt, until, type Stack } from './server.js';
import { story } from './story.js';
import { testWindow } from '../helpers/test-window.js';
import { Phone } from './phone.js';
import { added, demand, keys, openAtNewest } from './history-demand.js';
import { walkthroughCanRun } from './prerequisites.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));


/** Enrol through Settings and return the fingerprint to distinguish successive
 * keys. Keep the PIN form on Settings so session-list redraws cannot discard
 * partially typed PINs. */
async function enrolDeployKey(phone: Phone, pin: string): Promise<string> {
  // A second enrolment begins on Settings, where there is no gear.
  if (phone.$('[data-open-settings]')) phone.tap('[data-open-settings]');
  phone.tap('[data-deploy-enroll-toggle]');
  phone.typeInto('[data-deploy-enroll-pin]', pin);
  phone.typeInto('[data-deploy-enroll-pin2]', pin);
  phone.tap('[data-deploy-enroll-submit]');
  await phone.until(
    'the enrolment ceremony answered with a fingerprint',
    () => phone.$('[data-deploy-enroll-fp-value]')?.textContent,
    10000,
  );
  const fp = phone.$('[data-deploy-enroll-fp-value]')!.textContent ?? '';
  expect(fp).toMatch(/^[0-9a-f]{8}$/);
  return fp;
}

/** Return to the landing to display queued deploy cards. Arrival must not
 * navigate away from Settings or a session and destroy partially typed PINs. */
function leaveSettings(phone: Phone): void {
  if (phone.$('[data-settings-back]')) phone.tap('[data-settings-back]');
}

function approveDeployCard(phone: Phone, pin: string): void {
  phone.slide('[data-deploy-slide]');
  phone.typeInto('[data-deploy-pin]', pin);
  phone.tap('[data-deploy-submit]');
}


runIf('a build staged before the phone opens still renders, from the ring backlog', async () => {
  await story('deploy-from-bed', async (stack) => {
    // Stage while the phone is closed so this tests backlog rather than live delivery.
    const { requestId } = await stack.stageDeployCard({
      claimed_commit: 'cafefeed',
      claimed_summary: 'overnight build',
    });

    // Require tunnel-ring ingestion before opening. A staging socket write
    // alone does not establish that `cardlink.rs` parsed and ingested the card,
    // and could let live delivery satisfy a supposed backlog test.
    await stack.waitForUpdateFrame(
      (f) => f.type === 'deploy_card' && (f.body as { request_id?: string })?.request_id === requestId,
    );

    // Open a fresh device only after ingestion to exercise the app's
    // `update` backlog subscription without cached state.
    const phone = new Phone(stack);
    await phone.open();

    await phone.until(
      'the staged card renders on the session list',
      () => phone.$(`[data-deploy-request="${requestId}"]`),
      10000,
    );
    expect(phone.screen()).toContain('cafefeed');
    expect(phone.screen()).toContain('overnight build');
  });
}, 30000);


runIf('a card offered while the phone is open can be approved, and settles', async () => {
  await story('deploy-approve-settles', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();

    // Enrol first because an updater without a trusted key refuses every
    // `deploy_response`. See `deploy-identity.ts` for the signing contract.
    await enrolDeployKey(phone, '4242');
    leaveSettings(phone);

    // Stage after opening to exercise live delivery separately from backlog.
    const { requestId } = await stack.stageDeployCard({ claimed_commit: 'abc123ef' });

    await phone.until(
      'the offered card renders live',
      () => phone.$(`[data-deploy-request="${requestId}"]`),
      10000,
    );

    approveDeployCard(phone, '4242');

    // Require `installed`, which the fixture publishes only after independent
    // Node `crypto.verify` accepts the phone's signature. The phone uses noble,
    // while production uses Rust ed25519-dalek. Wrong PIN, forged signatures
    // and absent keys yield `refused` instead. See `verifyAndConsume` in the fixture.
    await phone.until(
      'the result settles as installed',
      () => phone.$('[data-deploy-result="installed"]'),
      10000,
    );
    expect(phone.$('[data-deploy-approve-section]')).toBeNull();
  });
}, 30000);

/** The update channel has no durable store. After tunnel restart its empty
 * ring can regain cards only through the still-running updater's state replay. */

runIf('a staged card survives a tunneld restart, replayed by the still-live updater', async () => {
  await story('deploy-survives-restart', async (stack) => {
    const { requestId } = await stack.stageDeployCard({ claimed_summary: 'pre-restart build' });
    await stack.waitForUpdateFrame(
      (f) => f.type === 'deploy_card' && (f.body as { request_id?: string })?.request_id === requestId,
    );

    // Empty the tunnel ring while retaining the updater process and its state.
    await stack.restartTunnel();

    // Use a new phone without cached cards. This establishes updater replay
    // into the new ring. The separate `deploy-commit-across-restart` story
    // keeps a phone open and checks its resubscription from zero because
    // tunnel sequence numbering restarts.
    const phone = new Phone(stack);
    await phone.open();

    await phone.until(
      'the card is still offered after the restart',
      () => phone.$(`[data-deploy-request="${requestId}"]`),
      10000,
    );
    expect(phone.screen()).toContain('pre-restart build');
  });
}, 30000);

/** Enrolment fingerprints use `Direct` with `seq: 0` on `update`. Intercept
 * them before cache deduplication or every fingerprint after the first can
 * be dropped as a duplicate. Two enrolments distinguish this from one-time success. */

runIf('the enrolment ceremony shows a fingerprint, twice, correlated by nonce', async () => {
  await story('deploy-ceremony', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();

    const first = await enrolDeployKey(phone, '1111');

    // Replacing the key creates a new keypair, so require a distinct
    // fingerprint rather than redisplaying the first.
    const second = await enrolDeployKey(phone, '2222');
    leaveSettings(phone);

    expect(second).not.toBe(first);

    // Finish enrolment after the desk fingerprint step.
    phone.tap('[data-open-settings]');
    phone.tap('[data-deploy-enroll-done]');
    expect(phone.$('[data-deploy-enroll-fp-value]')).toBeNull();
    expect(phone.screen()).toContain('Deploy key set up on this device.');
    expect(phone.$('[data-deploy-enroll-toggle]')?.textContent).toBe('Replace key');
  });
}, 30000);

/** Client expiry must remove the card without another server update.
 * A countdown label alone would leave the expired approval visible. */

runIf('a card past its own expiry leaves the screen', async () => {
  await story('deploy-card-expires', async (stack) => {
    // Allow setup, ring ingestion and pairing before expiry so the first
    // assertion establishes a live countdown rather than expired setup.
    const { requestId } = await stack.stageDeployCard({ ttl_ms: 3000 });
    await stack.waitForUpdateFrame(
      (f) => f.type === 'deploy_card' && (f.body as { request_id?: string })?.request_id === requestId,
    );

    const phone = new Phone(stack);
    await phone.open();
    await phone.until(
      'the card renders before it expires',
      () => phone.$(`[data-deploy-request="${requestId}"]`),
      10000,
    );
    expect(phone.$('[data-deploy-expires]')!.textContent).not.toContain('expired');

    // Require removal on local expiry without waiting for another redraw trigger.
    await phone.until(
      'the expired card has left the screen',
      () => phone.$(`[data-deploy-request="${requestId}"]`) === null,
      10000,
    );
  });
}, 30000);

// An interrupted deploy left its Deploy staged card on screen even after a
// force-close and reopen. Completed approvals must not remain or reappear.
/** Cancelled and expired cards must disappear without replacement content.
 * Replaying them after reload must not restore a completed approval. */

runIf('a cancelled card leaves the phone, and a reload does not bring it back', async () => {
  await story('deploy-card-cancelled', async (stack) => {
    const { requestId } = await stack.stageDeployCard({});
    await stack.waitForUpdateFrame(
      (f) => f.type === 'deploy_card' && (f.body as { request_id?: string })?.request_id === requestId,
    );
    const phone = new Phone(stack);
    await phone.open();
    await phone.until('the card renders', () => phone.$(`[data-deploy-request="${requestId}"]`), 10000);

    await tellUpdater(stack, { cmd: 'cancel', request_id: requestId });
    await phone.until('the cancelled card is gone', () => phone.$(`[data-deploy-request="${requestId}"]`) === null, 10000);
    expect(phone.$('[data-deploy-status]')).toBeNull();
    expect(phone.$('[data-deploy-result]')).toBeNull();

    // Replay card then withdrawal to the same device after reload.
    phone.dispose();
    const reloaded = new Phone(stack);
    reloaded.storage = phone.storage;
    await reloaded.open();
    await reloaded.until(
      'the reloaded device has been sent the withdrawal',
      () => reloaded.received('update', 'deploy_result', requestId) > 0,
      10000,
    );
    expect(reloaded.$(`[data-deploy-request="${requestId}"]`)).toBeNull();
    expect(reloaded.$('[data-deploy-status]')).toBeNull();
  });
}, 40000);

runIf('a card past its expiry leaves the phone, and a replayed one leaves again', async () => {
  await story('deploy-card-timed-out', async (stack) => {
    const { requestId } = await stack.stageDeployCard({ ttl_ms: 4000 });
    await stack.waitForUpdateFrame(
      (f) => f.type === 'deploy_card' && (f.body as { request_id?: string })?.request_id === requestId,
    );
    const phone = new Phone(stack);
    await phone.open();
    await phone.until('the card renders before it expires', () => phone.$(`[data-deploy-request="${requestId}"]`), 10000);

    // Exercise local expiry without an updater result.
    await phone.until('the expired card is gone', () => phone.$(`[data-deploy-request="${requestId}"]`) === null, 10000);
    expect(phone.$('[data-deploy-status]')).toBeNull();

    // The fake replays the card as an older updater would. The app measures
    // lifetime from arrival, so replay may display it for one more lifetime
    // before local expiry removes it.
    phone.dispose();
    const reloaded = new Phone(stack);
    reloaded.storage = phone.storage;
    await reloaded.open();
    await reloaded.until(
      'the reloaded device has been sent the old card',
      () => reloaded.received('update', 'deploy_card', requestId) > 0,
      10000,
    );
    await reloaded.until(
      'the replayed card has left again',
      () => reloaded.$(`[data-deploy-request="${requestId}"]`) === null,
      10000,
    );
  });
}, 40000);

/** The fake retains an approved install as `awaiting_commit` without
 * publishing it until reconnect, matching production publication after
 * daemon restarts. Later transitions are commanded explicitly by the story.
 * See the fixture header for those controls. */

declare const __BUILD_ID__: string;
const THIS_BUILD = __BUILD_ID__;

const SENTENCE_CHECKING = 'Checking the new version…';
const SENTENCE_INSTALLED = 'Deploy installed.';
const SENTENCE_NO_DEVICE = 'Deploy rolled back. The previous version is restored.';
const SENTENCE_ROLLBACK_FAILED = 'Rollback failed. The previous version could not be restored.';
const SENTENCE_LAST_FAILED = 'The last rollback failed.';

/** The helper keeps watchdog control commands local to these stories. Ordinary staging
 * uses `Stack.stageDeployCard`, which other walkthroughs share. */
async function tellUpdater(stack: Stack, cmd: Record<string, unknown>): Promise<Record<string, unknown>> {
  const answer = await new Promise<Record<string, unknown>>((resolve, reject) => {
    const sock = net.connect(path.join(stack.dir, 'stage.sock'));
    sock.on('connect', () => sock.write(JSON.stringify(cmd) + '\n'));
    let buf = '';
    sock.on('data', (chunk: Buffer) => {
      buf += chunk.toString('utf8');
      const idx = buf.indexOf('\n');
      if (idx < 0) return;
      try { resolve(JSON.parse(buf.slice(0, idx)) as Record<string, unknown>); } catch (err) { reject(err as Error); }
      sock.destroy();
    });
    sock.on('error', reject);
  });
  if (answer.ok !== true) throw new Error(`the fake updater refused ${String(cmd.cmd)}: ${String(answer.error)}`);
  return answer;
}

const STAGED_SERIAL = new Map<string, number>();

async function stageWatchdogCard(stack: Stack, candidateBuild: string, summary: string): Promise<string> {
  const ack = await tellUpdater(stack, {
    cmd: 'stage', watchdog: true, candidate_build: candidateBuild, claimed_summary: summary,
  });
  STAGED_SERIAL.set(ack.request_id as string, ack.serial as number);
  return ack.request_id as string;
}

async function commitsReceived(stack: Stack): Promise<{ device_id: string; request_id: string }[]> {
  const ack = await tellUpdater(stack, { cmd: 'commits' });
  return ack.commits as { device_id: string; request_id: string }[];
}

/** Approve an offered watchdog card using an already enrolled key. The fake
 * verifies the signature and retains `awaiting_commit` without publishing yet. */
async function approveWatchdogCard(phone: Phone, requestId: string): Promise<void> {
  await phone.until(
    'the watchdog card is offered',
    () => phone.$(`[data-deploy-request="${requestId}"]`),
    10000,
  );
  approveDeployCard(phone, '4242');
}

/** Wait for approval processing before restart or a commanded transition
 * so neither can run before the updater retains `awaiting_commit`. */
async function untilHeldAwaiting(phone: Phone, stack: Stack, requestId: string): Promise<void> {
  await phone.until(
    'the fake updater holds the approved install as awaiting a commit',
    () => readFileSync(path.join(stack.dir, 'server.log'), 'utf8')
      .includes(`response -> awaiting_commit for ${requestId}`),
    10000,
  );
}

/** Exclude the dismiss button label, the cause line and the explanation
 *  behind the line's ▸ from result-text comparisons. */
function resultSentence(phone: Phone, outcome: string): string | undefined {
  const main = phone.$(`[data-deploy-result="${outcome}"] .s-main`);
  return (main?.querySelector('.unfold-msg') ?? main)?.firstChild?.textContent ?? undefined;
}

runIf('a device open across the tunnel restart sees the check, commits once, and reads installed', async () => {
  await story('deploy-commit-across-restart', async (stack) => {
    const phone = new Phone(stack);
    // Shorten the visible duration for this story. Unit tests check the shipped constant.
    phone.installedVisibleMs = 1500;
    await phone.open();
    await enrolDeployKey(phone, '4242');
    leaveSettings(phone);

    const requestId = await stageWatchdogCard(stack, THIS_BUILD, 'watchdog build');
    await approveWatchdogCard(phone, requestId);
    await untilHeldAwaiting(phone, stack, requestId);
    expect(await commitsReceived(stack)).toEqual([]);

    // Before updater publication, show local checking state and remove
    // approval inputs to prevent another approval of the same request.
    await phone.until(
      'the approved card reads that the new build is being checked',
      () => phone.$(`[data-deploy-request="${requestId}"] [data-deploy-checking]`),
      10000,
    );
    const gap = phone.$(`[data-deploy-request="${requestId}"]`)!;
    expect(gap.querySelector('[data-deploy-checking]')!.textContent).toBe(SENTENCE_CHECKING);
    expect(gap.querySelector('[data-deploy-checking]')!.classList.contains('is-pending')).toBe(true);
    expect(gap.querySelector('[data-deploy-result]')).toBeNull();
    expect(gap.querySelector('[data-deploy-slide]')).toBeNull();
    expect(gap.querySelector('[data-deploy-pin]')).toBeNull();

    // Keep the same app instance across tunnel replacement and empty-ring
    // reconnect, without reopening the phone.
    const reconnectsBefore = phone.connectionTransitions('live');
    await stack.restartTunnel();
    await phone.until(
      'the phone has reconnected to the restarted tunnel',
      () => phone.connectionTransitions('live') > reconnectsBefore,
      20000,
    );

    await phone.until(
      'the card reads that the new build is being checked',
      () => resultSentence(phone, 'awaiting_commit') === SENTENCE_CHECKING,
      10000,
    );
    await until('the phone has sent its commit', async () => (await commitsReceived(stack)).length > 0, 10000);
    const commits = await commitsReceived(stack);
    expect(commits).toHaveLength(1);
    expect(commits[0]?.request_id).toBe(requestId);

    await tellUpdater(stack, { cmd: 'confirm', request_id: requestId });
    await phone.until(
      'the card reads installed',
      () => resultSentence(phone, 'installed') === SENTENCE_INSTALLED,
      10000,
    );
    expect(phone.$('[data-deploy-result="awaiting_commit"]')).toBeNull();
    // This app already has the candidate build and confirms without reload.
    // Retire the card and display only the installed status line.
    expect(phone.$(`[data-deploy-request="${requestId}"]`)).toBeNull();
    expect(phone.$(`[data-deploy-status="${requestId}"] [data-deploy-result="installed"]`)).not.toBeNull();
    // Require one commit per connection.
    expect(await commitsReceived(stack)).toHaveLength(1);

    await phone.until(
      'the installed line has put itself away',
      () => phone.$('[data-deploy-result="installed"]') === null && phone.$('[data-deploy-status]') === null,
      10000,
    );
    // After approval, a deploy card appeared again, possibly the same one. Approval
    // was refused because the request had already been approved and approval is single-use.
    // The card persisted until a force-close and reopen, which removed it but left the grey
    // refusal line. Neither the installed card nor that refusal should reappear.
    // A phone displayed the installed card again, then retained a refusal
    // after a second approval. The card must remain absent after its success
    // line expires.
    expect(phone.$('[data-deploy-request]')).toBeNull();
    expect(phone.$('[data-deploy-slide]')).toBeNull();

    // A repeated approval's refusal must not restore a retired card or
    // create a new status, either live or on replay.
    const toRefuse = phone.received('update', 'deploy_result', requestId);
    await tellUpdater(stack, {
      cmd: 'refuse', request_id: requestId, serial: STAGED_SERIAL.get(requestId),
      message: 'This request was already approved once. An approval is single-use.',
    });
    await phone.until(
      'the refusal reached the phone',
      () => phone.received('update', 'deploy_result', requestId) > toRefuse,
      10000,
    );
    expect(phone.$('[data-deploy-result="refused"]')).toBeNull();
    expect(phone.$('[data-deploy-status]')).toBeNull();

    // Carry storage across reload so previously shown results stay hidden.
    // Restart the tunnel again to check suppression on subsequent replay.
    phone.dispose();
    const reloaded = new Phone(stack);
    reloaded.storage = phone.storage;
    await reloaded.open();
    // Await checking, installed and refusal replay before asserting suppression.
    await reloaded.until(
      'the reloaded device has been sent the installed result and the refusal',
      () => reloaded.received('update', 'deploy_result', requestId) >= 3,
      10000,
    );
    expect(reloaded.$('[data-deploy-result="installed"]')).toBeNull();
    expect(reloaded.$('[data-deploy-result="refused"]')).toBeNull();
    expect(reloaded.$('[data-deploy-status]')).toBeNull();
    expect(reloaded.$('[data-deploy-request]')).toBeNull();
    const before = reloaded.connectionTransitions('live');
    const delivered = reloaded.received('update', 'deploy_result', requestId);
    await stack.restartTunnel();
    await reloaded.until('the reloaded device reconnected', () => reloaded.connectionTransitions('live') > before, 20000);
    await reloaded.until(
      'the replay arrived again',
      () => reloaded.received('update', 'deploy_result', requestId) > delivered,
      10000,
    );
    expect(reloaded.$('[data-deploy-result="installed"]')).toBeNull();

    // A separate storage map has no displayed-result history. Show installed
    // once on that device, then dismiss it automatically.
    reloaded.dispose();
    const other = new Phone(stack);
    other.installedVisibleMs = 1500;
    await other.open();
    await other.until(
      'a device that has not shown it yet draws it as a status line',
      () => other.$(`[data-deploy-status="${requestId}"] [data-deploy-result="installed"]`),
      10000,
    );
    expect(resultSentence(other, 'installed')).toBe(SENTENCE_INSTALLED);
    expect(other.$('[data-deploy-request]')).toBeNull();
    await other.until(
      'and it puts itself away',
      () => other.$('[data-deploy-result="installed"]') === null && other.$('[data-deploy-status]') === null,
      10000,
    );
  });
}, 60000);

runIf('an install nobody commits is rolled back, and the phone reads why', async () => {
  await story('deploy-no-commit-rolls-back', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await enrolDeployKey(phone, '4242');
    leaveSettings(phone);

    const requestId = await stageWatchdogCard(stack, THIS_BUILD, 'never confirmed');
    await approveWatchdogCard(phone, requestId);
    await untilHeldAwaiting(phone, stack, requestId);

    // Without restart no connection receives `awaiting_commit`, so no device
    // can confirm. Command rollback with the production `no_device_reached` reason.
    await tellUpdater(stack, { cmd: 'roll_back', request_id: requestId, reason: 'no_device_reached' });
    await phone.until(
      'the card reads that the update was rolled back because no device reached it',
      () => resultSentence(phone, 'rolled_back') === SENTENCE_NO_DEVICE,
      10000,
    );
    expect(await commitsReceived(stack)).toEqual([]);
  });
}, 60000);

runIf('an app on another build sends no commit and asks to reload onto the new one', async () => {
  await story('deploy-old-build-reloads', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await enrolDeployKey(phone, '4242');
    leaveSettings(phone);
    const modelId = await stack.startResident('deploy-history');
    await stack.waitForResidentSession(modelId);
    await stack.emitRecord(modelId, 'say-a-lot');
    const trace = path.join(stack.dir, 'traces', `trace%2F${modelId}.jsonl`);
    await until('the complete turn is in the trace store',
      () => readFileSync(trace, 'utf8').includes('"result":"echo: say-a-lot"'), 60_000);

    // Without service workers jsdom uses the reload fallback. Record reload
    // requests instead of navigating, and use a unique build ID because
    // the reload guard persists in this document's `sessionStorage`.
    const otherBuild = `tunel-shell-other-${Date.now().toString(16)}`;
    let reloads = 0;
    const loc = window.location as unknown as { reload: () => void };
    const originalReload = loc.reload;
    loc.reload = () => { reloads += 1; };
    try {
      const requestId = await stageWatchdogCard(stack, otherBuild, 'a build this app is not');
      await approveWatchdogCard(phone, requestId);
      await untilHeldAwaiting(phone, stack, requestId);
      await openAtNewest(phone, modelId, 'record-600');
      const newest = keys(phone);
      demand(phone);
      await Promise.resolve();
      await stack.restartTunnel();
      expect(await added(phone, newest)).toBe(100);
      phone.tap('[data-back]');

      await phone.until(
        'the card reads that the new build is being checked',
        () => resultSentence(phone, 'awaiting_commit') === SENTENCE_CHECKING,
        20000,
      );
      await phone.until('the app asked to reload onto the new build', () => reloads > 0, 10000);
      // Allow time for a forbidden commit after the reconnect's `models` frame.
      await testWindow(1500, 'room for a commit the old build must not send');
      expect(await commitsReceived(stack)).toEqual([]);
      expect(reloads).toBe(1);

      phone.dispose();
      const reloaded = new Phone(stack);
      reloaded.storage = phone.storage;
      await reloaded.open();
      await openAtNewest(reloaded, modelId, 'record-600');
      expect(keys(reloaded)).toEqual(newest);
      reloaded.deliverRawFrame({ op: 'history', channel: `trace/${modelId}`, rid: 1, frames: [] });
      expect(keys(reloaded)).toEqual(newest);
    } finally {
      loc.reload = originalReload;
    }
  });
}, 150_000);

runIf('a failed rollback warns with no ×, through a later rollback, and leads the next card', async () => {
  await story('deploy-rollback-failed-warns', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await enrolDeployKey(phone, '4242');
    leaveSettings(phone);

    const first = await stageWatchdogCard(stack, THIS_BUILD, 'first build');
    await approveWatchdogCard(phone, first);
    await untilHeldAwaiting(phone, stack, first);
    await tellUpdater(stack, { cmd: 'rollback_failed', request_id: first, message: 'restore copy unreadable' });

    await phone.until(
      'the card reads that the rollback failed',
      () => resultSentence(phone, 'rollback_failed') === SENTENCE_ROLLBACK_FAILED,
      10000,
    );
    expect(phone.$('[data-deploy-result="rollback_failed"] [data-dismiss]')).toBeNull();

    // A subsequent card must lead with the rollback warning while retaining
    // the ordinary approval slider.
    const second = await stageWatchdogCard(stack, THIS_BUILD, 'the fix');
    await phone.until(
      'the next card is offered',
      () => phone.$(`[data-deploy-request="${second}"]`),
      10000,
    );
    const card = phone.$(`[data-deploy-request="${second}"]`)!;
    const warning = card.querySelector('[data-deploy-rollback-warning]');
    expect(warning?.textContent).toBe(SENTENCE_LAST_FAILED);
    expect(warning?.querySelector('[data-dismiss]')).toBeNull();
    expect(card.querySelector('[data-deploy-claimed]')!.compareDocumentPosition(warning!)
      & Node.DOCUMENT_POSITION_PRECEDING).toBeTruthy();
    expect(card.textContent).toContain('Slide to approve');
    expect(card.textContent).not.toContain('Install over');

    // A later successful rollback must not clear the earlier rollback-failure warning.
    approveDeployCard(phone, '4242');
    await untilHeldAwaiting(phone, stack, second);
    await tellUpdater(stack, { cmd: 'roll_back', request_id: second, reason: 'no_device_reached' });
    await phone.until(
      'the second card reads rolled back',
      () => resultSentence(phone, 'rolled_back') === SENTENCE_NO_DEVICE,
      10000,
    );
    const standing = phone.all('[data-deploy-rollback-warning]');
    expect(standing).toHaveLength(1);
    expect(standing[0]?.querySelector('[data-dismiss]')).toBeNull();

    // Empty the ring so a new device receives only current updater state.
    // The warning must persist on a result even without its original card.
    phone.dispose();
    await stack.restartTunnel();
    const late = new Phone(stack);
    await late.open();
    await late.until(
      'a device opened afterwards reads the rollback and the standing warning',
      () => late.$(`[data-deploy-status="${second}"] [data-deploy-rollback-warning]`),
      10000,
    );
    expect(resultSentence(late, 'rolled_back')).toBe(SENTENCE_NO_DEVICE);
    const lateWarning = late.$('[data-deploy-rollback-warning]')!;
    expect(lateWarning.textContent).toBe(SENTENCE_ROLLBACK_FAILED);
    expect(lateWarning.querySelector('[data-dismiss]')).toBeNull();
  });
}, 60000);

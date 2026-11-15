// @vitest-environment jsdom
//
// Phone-approved deploys, driven end to end: a real `tunneld`, a real
// `tunel-cp`, and a fake updater (`fixtures/fake-updater.mjs`) standing in
// for the root-owned `tunel-updated` daemon — real sockets, the real NDJSON
// `card.sock` wire, real ed25519 verification of whatever the phone actually
// signs, but no root and no desk `trust` ceremony. See that fixture's own
// module doc for exactly what is real and what is not.
//
// The one story every other one here answers to: a plan review
// found that the `update` channel's `backlog` subscribe would deliver
// nothing for a card staged while the app was closed — the exact case the
// whole feature exists for — and that this would pass every test that
// publishes a card *live*, after the phone has already opened. So
// `deploy-from-bed` stages first and opens the phone second, and it is
// written first in this file for the same reason it is first in the brief:
// everything else here is secondary to it.
//
// Its own file rather than more of `stories.test.ts`, because vitest runs
// files in parallel.
import { test, expect } from 'vitest';
import net from 'node:net';
import path from 'node:path';
import { readFileSync } from 'node:fs';
import { binariesBuilt, until, type Stack } from './server.js';
import { story } from './story.js';
import { testWindow } from '../helpers/test-window.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));

/* ---------------------------------------------------------------------------
 * Small helpers shared by more than one story below.
 * ------------------------------------------------------------------------- */

/** Runs the enrolment ceremony the way an operator's thumb does: open Settings,
 *  open the panel, type the PIN twice, submit, wait for the fingerprint the
 *  (fake) updater answered with. Returns that fingerprint so a caller can tell
 *  two ceremonies apart.
 *
 *  The gear is the first tap now. The control used to sit in the session list's
 *  masthead; it moved to a screen of its own, because a panel with two PIN
 *  fields hanging off the corner of a list that redraws every few seconds is
 *  where a half-typed PIN goes to die. */
async function enrolDeployKey(phone: Phone, pin: string): Promise<string> {
  // Only if we are not already there: a second ceremony in one story starts
  // from the screen the first one left us on, and there is no gear on it.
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

/** Backs out of Settings to the session list, which is where a deploy card
 *  lands.
 *
 *  A card arriving while Settings is open waits until the operator comes back —
 *  the same as one arriving while a session is open, which was already true
 *  before Settings existed. It is *not* dismissed by jumping the screen away:
 *  the panel behind it has two PIN fields, and yanking the view out from under
 *  a half-typed PIN is the exact failure this whole control is arranged to
 *  avoid. The card is not urgent in the way a half-typed key is fragile.
 */
function leaveSettings(phone: Phone): void {
  if (phone.$('[data-settings-back]')) phone.tap('[data-settings-back]');
}

/** Slides the offered card's approve control and types a PIN — the two-step
 *  gesture `views/deploy.ts`'s own tests already pin at the unit level; here
 *  it drives the real control against a real card actually on screen. */
function approveDeployCard(phone: Phone, pin: string): void {
  phone.slide('[data-deploy-slide]');
  phone.typeInto('[data-deploy-pin]', pin);
  phone.tap('[data-deploy-submit]');
}

/* ---------------------------------------------------------------------------
 * The non-negotiable story: staged before the phone ever opens.
 * ------------------------------------------------------------------------- */

runIf('a build staged before the phone opens still renders, from the ring backlog', async () => {
  await story('deploy-from-bed', async (stack) => {
    // Staged first — the operator is asleep, nothing is watching yet.
    const { requestId } = await stack.stageDeployCard({
      claimed_commit: 'cafefeed',
      claimed_summary: 'overnight build',
    });

    // Confirmed to have actually reached tunneld's own ring — not merely
    // that the fake updater's own push into the socket returned, which
    // proves nothing about whether `cardlink.rs` read, parsed and
    // `Hub::ingest`ed it. This is the fact the rest of the story rests on:
    // without it, a flaky pass here would say nothing about the case under
    // test at all.
    await stack.waitForUpdateFrame(
      (f) => f.type === 'deploy_card' && (f.body as { request_id?: string })?.request_id === requestId,
    );

    // Only now does the phone open — pairing, `run()`, the unconditional
    // `conn.subscribe('update', 'backlog')` in `app.ts`, all of it starting
    // from a clean device that has seen nothing.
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

/* ---------------------------------------------------------------------------
 * Live arrival, approval, and the fake updater's own verified signature.
 * ------------------------------------------------------------------------- */

runIf('a card offered while the phone is open can be approved, and settles', async () => {
  await story('deploy-approve-settles', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();

    // Enrol a deploy key first — the ceremony has to have happened before
    // any card can be approved at all; an empty set of trusted keys refuses
    // every `deploy_response`; see `deploy-identity.ts`'s own module doc.
    await enrolDeployKey(phone, '4242');
    leaveSettings(phone);

    // Staged only now, with the phone already open and subscribed live —
    // the ordinary case, as opposed to `deploy-from-bed`'s.
    const { requestId } = await stack.stageDeployCard({ claimed_commit: 'abc123ef' });

    await phone.until(
      'the offered card renders live',
      () => phone.$(`[data-deploy-request="${requestId}"]`),
      10000,
    );

    approveDeployCard(phone, '4242');

    // Settling on the phone is possible only if the fake updater's own
    // independent ed25519 verification (Node's `crypto.verify`, not the
    // noble curve this device signed with, and not the Rust ed25519-dalek
    // the real daemon would use) accepted the signature — see
    // `fixtures/fake-updater.mjs`'s `verifyAndConsume`. A wrong PIN, a
    // forged signature, or no enrolled key at all all render as
    // `[data-deploy-result="refused"]` instead; asserting `"installed"`
    // here is asserting that a genuine ed25519 signature crossed the whole
    // link and was checked by a third, independent implementation.
    await phone.until(
      'the result settles as installed',
      () => phone.$('[data-deploy-result="installed"]'),
      10000,
    );
    expect(phone.$('[data-deploy-approve-section]')).toBeNull();
  });
}, 30000);

/* ---------------------------------------------------------------------------
 * A card surviving a `tunneld` restart — the one path `update`'s own ring
 * has no store to fall back on, so persistence has to come from the updater
 * replaying its own state on reconnect, not from anything tunneld remembers.
 * ------------------------------------------------------------------------- */

runIf('a staged card survives a tunneld restart, replayed by the still-live updater', async () => {
  await story('deploy-survives-restart', async (stack) => {
    const { requestId } = await stack.stageDeployCard({ claimed_summary: 'pre-restart build' });
    await stack.waitForUpdateFrame(
      (f) => f.type === 'deploy_card' && (f.body as { request_id?: string })?.request_id === requestId,
    );

    // `restartTunnel()` kills and respawns `tunneld` — the in-memory ring
    // that the first card was published into is gone with it — and does
    // not touch the fake updater, which stays up the whole time and waits
    // out its own `until` for the reconnect (see `Stack.restartTunnel`'s own
    // comment on why nothing here restarts the updater too).
    await stack.restartTunnel();

    // A fresh device opening cold against the NEW tunneld, never having
    // cached anything from the old one — the same shape `deploy-from-bed`
    // exercises, but here the fact under test is not "did staging outrun
    // opening" but "does state survive tunneld's own memory being wiped."
    // `Conn`'s own reconnect-and-resume path (a *live* phone carried across
    // the restart) is a different case, and `deploy-commit-across-restart`
    // below is the story for it: the app now asks for `update` from 0 on
    // every reconnect, because the fresh ring numbers from the start again.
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

/* ---------------------------------------------------------------------------
 * The ceremony, and the hard requirement carried forward from earlier work: a
 * `deploy_fingerprint` rides `Direct`/`seq: 0` on the `update` channel, the
 * same shape every enrolment answer does — so without the phone's own
 * above-the-cache interception, a SECOND fingerprint is indistinguishable
 * from a repeat of the first and is silently dropped by the trace cache's
 * ordinary sequence dedup. Two enrolments in one story is what actually
 * exercises that: one alone cannot tell "shown once" from "shown once, and
 * every later one lost."
 * ------------------------------------------------------------------------- */

runIf('the enrolment ceremony shows a fingerprint, twice, correlated by nonce', async () => {
  await story('deploy-ceremony', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();

    const first = await enrolDeployKey(phone, '1111');

    // A second ceremony replaces the device's own key: once `hasKey` is true
    // the button reads "Replace key", and tapping it opens the PIN form over
    // the fingerprint step (`views/deploy-enroll.ts`). Each ceremony
    // generates a genuinely fresh keypair, so the two fingerprints below
    // are two different facts, not the same one shown twice.
    const second = await enrolDeployKey(phone, '2222');
    leaveSettings(phone);

    expect(second).not.toBe(first);

    // Done, after typing the fingerprint at the computer: K8.
    phone.tap('[data-open-settings]');
    phone.tap('[data-deploy-enroll-done]');
    expect(phone.$('[data-deploy-enroll-fp-value]')).toBeNull();
    expect(phone.screen()).toContain('Deploy key set up on this device.');
    expect(phone.$('[data-deploy-enroll-toggle]')?.textContent).toBe('Replace key');
  });
}, 30000);

/* ---------------------------------------------------------------------------
 * A card past its own expiry renders as expired — client-side only
 * (`views/deploy.ts`'s `countdown`), so this also proves the countdown
 * recomputes against a real clock on a real redraw rather than freezing at
 * whatever it said when the card first arrived.
 * ------------------------------------------------------------------------- */

runIf('a card past its own expiry leaves the screen', async () => {
  await story('deploy-card-expires', async (stack) => {
    // Long enough that pairing, opening and the first render (which all
    // take real wall-clock time — staging, the ring round trip, a Noise
    // handshake) reliably land before it, so the assertion just below is
    // checking the countdown's own arithmetic and not a race against this
    // story's own setup.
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

    // Past `ttl_ms` the phone's own clock takes the card away. It used to
    // stay on screen reading "expired" until something redrew it.
    await phone.until(
      'the expired card has left the screen',
      () => phone.$(`[data-deploy-request="${requestId}"]`) === null,
      10000,
    );
  });
}, 30000);

/* ---------------------------------------------------------------------------
 * The operator: "the recently interrupted 'deploy card' (UPDATE STAGED)
 * remains in the screen, even after force-closing the app."
 * A card whose stage was cancelled, or that ran out its time, leaves the
 * phone with nothing drawn in its place, and a reload does not bring it back.
 * ------------------------------------------------------------------------- */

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

    // The same device reloading is replayed the card and then its withdrawal.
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

    // No updater word follows: the phone's own clock takes the card away.
    await phone.until('the expired card is gone', () => phone.$(`[data-deploy-request="${requestId}"]`) === null, 10000);
    expect(phone.$('[data-deploy-status]')).toBeNull();

    // The fake updater still replays the card to every new connection, as an
    // older updater would. Its life is counted from arrival, so it is drawn
    // for one more lifetime and then goes again.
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

/* ---------------------------------------------------------------------------
 * The watchdog, end to end. The fake updater holds an approved watchdog
 * install as `awaiting_commit` without publishing it — the real one publishes
 * that only after restarting both daemons — so the restarted `tunneld`'s
 * redial is the first thing that can carry it to a phone, exactly as in
 * production. Every later word is said on the story's command; see the
 * fixture's module comment.
 * ------------------------------------------------------------------------- */

/** The build id the app under test reports: the vitest define for
 *  `__BUILD_ID__` (`pwa/vitest.config.ts`). */
const THIS_BUILD = 'tunel-shell-under-test';

const SENTENCE_CHECKING = 'Checking the new build…';
const SENTENCE_INSTALLED = 'Update installed.';
const SENTENCE_NO_DEVICE = 'Update rolled back. The previous build is restored.';
const SENTENCE_ROLLBACK_FAILED = 'Rollback failed. The previous build could not be restored.';
const SENTENCE_LAST_FAILED = 'The last rollback failed.';

/** One line to the fake updater's test-only control socket, one line back.
 *  `Stack.stageDeployCard` covers only an ordinary stage; the watchdog's
 *  words are this file's alone, so they are spoken here rather than widening
 *  the stack every other story shares. */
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

/** The serial each watchdog stage was given, by request id. */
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

/** Enrols, then approves the watchdog card for `requestId` once it is on the
 *  landing. The fake updater verifies the signature and holds the install as
 *  awaiting, publishing nothing yet. */
async function approveWatchdogCard(phone: Phone, requestId: string): Promise<void> {
  await phone.until(
    'the watchdog card is offered',
    () => phone.$(`[data-deploy-request="${requestId}"]`),
    10000,
  );
  approveDeployCard(phone, '4242');
}

/** Waits until the fake updater's log says it holds the approved install as
 *  awaiting, so a restart or a later word cannot outrun the approval it is
 *  meant to follow. */
async function untilHeldAwaiting(phone: Phone, stack: Stack, requestId: string): Promise<void> {
  await phone.until(
    'the fake updater holds the approved install as awaiting a commit',
    () => readFileSync(path.join(stack.dir, 'server.log'), 'utf8')
      .includes(`response -> awaiting_commit for ${requestId}`),
    10000,
  );
}

/** The sentence a deploy banner reads, without the dismiss control's label. */
function resultSentence(phone: Phone, outcome: string): string | undefined {
  return phone.$(`[data-deploy-result="${outcome}"] .s-main`)?.firstChild?.textContent ?? undefined;
}

runIf('a device open across the tunnel restart sees the check, commits once, and reads installed', async () => {
  await story('deploy-commit-across-restart', async (stack) => {
    const phone = new Phone(stack);
    // Short, so the story need not wait the real delay; the unit test pins
    // the constant itself.
    phone.installedVisibleMs = 1500;
    await phone.open();
    await enrolDeployKey(phone, '4242');
    leaveSettings(phone);

    const requestId = await stageWatchdogCard(stack, THIS_BUILD, 'watchdog build');
    await approveWatchdogCard(phone, requestId);
    await untilHeldAwaiting(phone, stack, requestId);
    expect(await commitsReceived(stack)).toEqual([]);

    // The gap: the approval is in and the updater has published nothing
    // yet. The card says so in this device's own words, and nothing on it
    // can be slid or typed into again.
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

    // What a deploy does to the phone's link: the tunnel it is connected to
    // goes away and a new one, with an empty ring, takes its place. The
    // phone is not reopened — this is the same `run()`, reconnecting.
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

    // The updater accepts the commit; the phone is told.
    await tellUpdater(stack, { cmd: 'confirm', request_id: requestId });
    await phone.until(
      'the card reads installed',
      () => resultSentence(phone, 'installed') === SENTENCE_INSTALLED,
      10000,
    );
    expect(phone.$('[data-deploy-result="awaiting_commit"]')).toBeNull();
    // This phone already ran the candidate build, so it confirmed without a
    // reload. The installed request's card is over: the line is drawn alone.
    expect(phone.$(`[data-deploy-request="${requestId}"]`)).toBeNull();
    expect(phone.$(`[data-deploy-status="${requestId}"] [data-deploy-result="installed"]`)).not.toBeNull();
    // Once per connection: nothing on this link asked again.
    expect(await commitsReceived(stack)).toHaveLength(1);

    // The green line puts itself away, without a tap.
    await phone.until(
      'the installed line has put itself away',
      () => phone.$('[data-deploy-result="installed"]') === null && phone.$('[data-deploy-status]') === null,
      10000,
    );
    // The operator: "I approved the deployment. But another one (or the same
    // one) appeared. I approved that one as well, but it said “Refused. This
    // request was already approved once. An approval is single-use.” I force
    // closed the app because that card was not leaving. I opened it again and
    // the card was gone but the message in grey remains."
    // The card does not come back once the green line has gone.
    expect(phone.$('[data-deploy-request]')).toBeNull();
    expect(phone.$('[data-deploy-slide]')).toBeNull();

    // A refusal of that request reaches the ring, as a second approval's did.
    // No device holds its card, so none draws it, now or on a replay.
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

    // The same device reloading (its storage carried over) is sent the
    // result again and does not draw it: it has already shown it once. A tunnel
    // restart under that page replays it once more, and it still stays away.
    phone.dispose();
    const reloaded = new Phone(stack);
    reloaded.storage = phone.storage;
    await reloaded.open();
    // The ring replays the check, the install and the refusal, in that order.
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

    // A different device, with storage of its own, connecting after the
    // install has never shown it: it draws "Update installed" once, then loses
    // it by itself.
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

    // No restart, so no connection ever carried `awaiting_commit` and
    // nothing could commit: the deadline passes and the updater restores
    // the previous build.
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

    // jsdom has no service worker, so the app takes the Safari-tab branch
    // and reloads; the stand-in `location` records the ask instead of
    // reloading. A build id unique to this run, because the reload guard is
    // kept in this document's `sessionStorage`.
    const otherBuild = `tunel-shell-other-${Date.now().toString(16)}`;
    let reloads = 0;
    const loc = window.location as unknown as { reload: () => void };
    const originalReload = loc.reload;
    loc.reload = () => { reloads += 1; };
    try {
      const requestId = await stageWatchdogCard(stack, otherBuild, 'a build this app is not');
      await approveWatchdogCard(phone, requestId);
      await untilHeldAwaiting(phone, stack, requestId);
      await stack.restartTunnel();

      await phone.until(
        'the card reads that the new build is being checked',
        () => resultSentence(phone, 'awaiting_commit') === SENTENCE_CHECKING,
        20000,
      );
      await phone.until('the app asked to reload onto the new build', () => reloads > 0, 10000);
      // The commit would follow the `models` frame within a moment of the
      // reconnect; the window is long enough for one to have crossed.
      await testWindow(1500, 'room for a commit the old build must not send');
      expect(await commitsReceived(stack)).toEqual([]);
      expect(reloads).toBe(1);
    } finally {
      loc.reload = originalReload;
    }
  });
}, 60000);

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

    // The fix, staged by a resident: the card leads with the failure, and
    // it keeps the ordinary slide.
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
    // It leads: nothing of the card's own comes before it.
    expect(card.querySelector('[data-deploy-claimed]')!.compareDocumentPosition(warning!)
      & Node.DOCUMENT_POSITION_PRECEDING).toBeTruthy();
    expect(card.textContent).toContain('Slide to approve');
    expect(card.textContent).not.toContain('Install over');

    // That one rolls back cleanly, and the warning stays.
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

    // After a restart the ring holds only what the updater re-sends, its
    // current state: the result, with no card. A device that connects then
    // still reads the failure, because the flag rides the result too.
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

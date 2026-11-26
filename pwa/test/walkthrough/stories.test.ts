// @vitest-environment jsdom
//
// Walkthrough stories drive the app's real entry point against real daemons and residents
// in the order an operator uses controls. Isolated view tests can pass with a present but
// inert control. The target-size check measures geometry one screen at a time, without
// verifying the result of a tap.
//
// Stories use long timeouts because each one boots a control plane and a resident, then
// waits for actual app transitions.
import { test, expect } from 'vitest';
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { spawn } from 'node:child_process';
import path from 'node:path';
import { binariesBuilt, until, FAKE_HARNESS } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';
import { Conn } from '../../src/conn.js';
import { type Frame } from '../../src/wire.js';
import { testWindow } from '../helpers/test-window.js';

/** The app coalesces redraws through `render-schedule.ts`. A redraw queued before this
 * helper runs before its callback, so inspect the screen after the callback. */
function nextAnimationFrame(): Promise<void> {
  return new Promise((resolve) => { requestAnimationFrame(() => resolve()); });
}

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));

runIf('a session that is already running is there when the app opens', async () => {
  await story('cold-open', async (stack) => {
    const modelId = await stack.startResident('alpha');
    const phone = new Phone(stack);
    await phone.open();

    await phone.until('the running session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);
    expect(phone.screen()).toContain('alpha');
  });
}, 60000);

// Show the running bundle's compile-time identity to distinguish an ineffective fix from
// an update that never arrived. Cache Storage can contain a build that is not executing,
// and jsdom provides no Cache Storage.
runIf('the app says which bundle it is running', async () => {
  await story('build-id', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();

    // Keep the diagnostic build id in Settings rather than the session list.
    await phone.until('the app is on screen', () => phone.$('[data-open-settings]'), 10000);
    expect(phone.$('[data-build-id]')).toBeNull();
    phone.tap('[data-open-settings]');
    await phone.until('the build id is on the settings screen', () => phone.$('[data-build-id]'), 10000);
    expect(phone.$('[data-build-id]')?.textContent).toContain('tunel-shell-under-test');
  });
}, 60000);

runIf('a running session shows what it has already done', async () => {
  await story('running-history', async (stack) => {
    const modelId = await stack.startResident('alpha');
    const phone = new Phone(stack);
    await phone.open();
    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);

    // Complete a turn before reopening so the next visit must replay history rather than
    // display a new reply.
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));
    await phone.untilTakesMessages(modelId);
    phone.typeInto('[data-chat]', 'remember this');
    phone.slide('[data-send]');
    await phone.until('its work is on the screen', () => phone.screen().includes('echo: remember this'), 15000);
    phone.tap('[data-back]');

    phone.openResident(modelId);
    await phone.until('the history is there again', () => phone.screen().includes('echo: remember this'), 10000);
  });
}, 60000);

runIf('a message to a running session is answered', async () => {
  await story('chat', async (stack) => {
    // Start after opening the app to isolate chat delivery from discovery of an already
    // running session, which has its own story.
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await stack.startResident('beta');

    await phone.until('the new session appears on the list', () => phone.$(`[data-model="${modelId}"]`), 10000);
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));

    await phone.untilTakesMessages(modelId);
    phone.typeInto('[data-chat]', 'are you there');
    phone.slide('[data-send]');
    await phone.until('the model answers', () => phone.screen().includes('echo: are you there'), 15000);
  });
}, 60000);

// Claude's closing `result` often repeats the assistant reply. Retain that record in
// storage and the cache while suppressing its duplicate rendering. Wait for the cached
// record before counting visible replies, so the check includes the end of the turn.
runIf('a repeated final message is drawn once', async () => {
  await story('result-drawn-once', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await stack.startResident('omicron');
    await phone.until('the new session appears on the list', () => phone.$(`[data-model="${modelId}"]`), 10000);
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));

    await phone.untilTakesMessages(modelId);
    phone.typeInto('[data-chat]', 'say it once');
    phone.slide('[data-send]');
    const resultArrived = (): boolean => phone.frames(`trace/${modelId}`).some((frame) => {
      const body = frame.body as { type?: unknown; result?: unknown } | null;
      return body?.type === 'result' && body.result === 'echo: say it once';
    });
    await phone.until('the reply and the result that ends its turn have both arrived',
      () => phone.screen().includes('echo: say it once') && resultArrived(), 15000);
    // Allow the duplicate's coalesced render before counting visible replies.
    await testWindow(300, 'a second drawing of the reply would have rendered in this');

    const times = phone.screen().split('echo: say it once').length - 1;
    expect(times, `the reply is drawn once; the screen reads: ${phone.screen().slice(-400)}`).toBe(1);
    expect(phone.screen(), 'no duplicate carrying the turn duration').not.toContain('echo: say it once (0.0s)');
  });
}, 60000);

runIf('a message you send is on the screen you sent it from', async () => {
  await story('sent-message-visible', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await stack.startResident('nu');

    await phone.until('the new session appears on the list', () => phone.$(`[data-model="${modelId}"]`), 10000);
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));

    await phone.untilTakesMessages(modelId);
    phone.typeInto('[data-chat]', 'what is in this folder?');
    phone.slide('[data-send]');

    // Require a delivered user row. The fake harness echoes the prompt, so a whole-screen
    // search could pass without the user record. Exclude `.is-undelivered` too:
    // `chatFailureRow` renders the typed text with that class, which would let a failed
    // send satisfy a bare `.tline.is-user` check.
    await phone.until(
      'the words the user typed are in the trace',
      () => phone.all('.tline.is-user:not(.is-undelivered)').some((el) => el.textContent?.includes('what is in this folder?')),
      15000,
    );

    // A skill body has the same `user` record type but no `tunel_origin` marker. Render
    // that harness-injected context as a collapsed tool item rather than attributing it
    // to the operator.
    phone.typeInto('[data-chat]', 'inject-a-skill');
    phone.slide('[data-send]');

    await phone.until(
      'the injected record lands as collapsed context',
      () => phone.all('.tool[data-tool="context"]').some((el) => el.textContent?.includes('name: some-skill')),
      15000,
    );
    expect(
      phone.all('.tline.is-user:not(.is-undelivered)').some((el) => el.textContent?.includes('name: some-skill')),
    ).toBe(false);
  });
}, 60000);

runIf('a message is sent by sliding, not by brushing the screen', async () => {
  await story('slide-to-send', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await stack.startResident('sigma');

    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'), 15000);

    await phone.untilTakesMessages(modelId);
    phone.typeInto('[data-chat]', 'hello from a slide');

    // Taps on the knob or track must not send a partial draft to the resident's stdin.
    // Delivery cannot be undone.
    phone.tap('[data-send]');
    phone.brush('[data-send]');
    expect((phone.$('[data-chat]') as HTMLTextAreaElement).value).toBe('hello from a slide');

    // The resident answered chats within a few hundred milliseconds in these stories.
    // Allow 1500 ms for that echo to expose an accidental send.
    await testWindow(1500, 'a message that had been sent would have come back in this');
    expect(phone.all('.tline.is-user:not(.is-undelivered)').some((el) => el.textContent?.includes('hello from a slide'))).toBe(false);
    expect(phone.screen()).not.toContain('echo: hello from a slide');

    phone.slide('[data-send]');

    // Require a delivered user row: the echoed reply alone does not establish that the
    // user record was stored. Exclude `.is-undelivered`, since `chatFailureRow` repeats
    // the typed text on failed sends. Also require the composer to clear after delivery
    // begins.
    await phone.until(
      'the words the user typed are in the trace',
      () => phone.all('.tline.is-user:not(.is-undelivered)').some((el) => el.textContent?.includes('hello from a slide')),
      15000,
    );
    expect((phone.$('[data-chat]') as HTMLTextAreaElement).value).toBe('');
  });
}, 60000);

runIf('a tapped tool disclosure survives a new frame', async () => {
  await story('disclosure', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await stack.startResident('theta');

    await phone.until('the new session appears on the list', () => phone.$(`[data-model="${modelId}"]`), 10000);
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));

    await phone.untilTakesMessages(modelId);
    // Trigger `fixtures/fake-harness.sh` to produce a real `tool_use` record instead of
    // supplying a frame to the view.
    phone.typeInto('[data-chat]', 'use-a-tool please');
    phone.slide('[data-send]');
    await phone.until('a tool disclosure appears', () => phone.$('[data-tool="Bash"] summary'), 15000);

    // Device reports found tappable but blank tool strips. Require readable summary text,
    // not only a disclosure element.
    const tool = phone.$('details.tool');
    expect(tool).not.toBeNull();
    const summaryText = (tool!.querySelector('summary')?.textContent ?? '').trim();
    expect(summaryText.length).toBeGreaterThan(0);
    expect(tool!.querySelector('summary .toolrow')).not.toBeNull();

    // Tap the real disclosure to exercise native `<details>` behavior. Assigning `.open`,
    // as unit tests do, checks state retention without checking interaction.
    phone.tap('[data-tool="Bash"] summary');
    expect((phone.$('[data-tool="Bash"]') as HTMLDetailsElement).open).toBe(true);

    // Compare row nodes, since equal counts cannot detect replacement with identical
    // markup. Node replacement loses expanded disclosures, selected card options and
    // gestures already in progress.
    const rowsBefore = Array.from(phone.root.querySelectorAll('[data-tail] > [data-key]'));
    expect(rowsBefore.length).toBeGreaterThan(0);
    // Record per-tail rebuild counts and reasons before and after the exchange to locate
    // replacement or row shifts. A last-rebuild reason alone could describe an older
    // render. Scope queries to this phone's root so another phone cannot affect
    // comparisons.
    const tailsNow = (): string => Array.from(phone.root.querySelectorAll('[data-tail]'))
      .map((t, i) => `#${i}`
        + ` rows=${t.querySelectorAll(':scope > [data-key]').length}`
        + ` rebuilds=${t.getAttribute('data-tail-rebuilds')}`
        + ` last=${t.getAttribute('data-tail-rebuild')}`)
      .join('; ');
    const tailsBefore = tailsNow();

    // Deliver a real second exchange to trigger the redraw, rather than calling a view
    // function again.
    phone.typeInto('[data-chat]', 'still there');
    phone.slide('[data-send]');
    await phone.until('the model answers again', () => phone.screen().includes('echo: still there'), 15000);

    expect((phone.$('[data-tool="Bash"]') as HTMLDetailsElement).open).toBe(true);

    // Append new rows without rebuilding existing ones, preserving interaction state and
    // avoiding work proportional to the conversation on every record.
    const rowsAfter = Array.from(phone.root.querySelectorAll('[data-tail] > [data-key]'));
    expect(rowsAfter.length).toBeGreaterThan(rowsBefore.length);
    // Include diagnostics in the first failure because it must be diagnosed without
    // rerunning. A node absent from the document indicates removal, with per-tail rebuild
    // data locating the cause. A retained node at a different index indicates a preceding
    // row insertion or removal, located by the per-tail counts.
    const moved = rowsBefore.findIndex((row, i) => rowsAfter[i] !== row);
    const why = `first row that moved: index ${moved}`
      + `, still in the document: ${moved >= 0 && document.contains(rowsBefore[moved]!)}`
      + `, on this phone's screen: ${moved >= 0 && phone.root.contains(rowsBefore[moved]!)}`
      + ` | tails before: ${tailsBefore} | tails after: ${tailsNow()}`;
    rowsBefore.forEach((row, i) => expect(rowsAfter[i], why).toBe(row));
  });
}, 60000);

runIf('a message is answered after the control plane restarts under an idle session', async () => {
  await story('deploy-restart', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await stack.startResident('gamma');

    await phone.until('the session appears on the list', () => phone.$(`[data-model="${modelId}"]`), 10000);
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));

    // Restart the control plane as a deploy does while leaving the resident idle.
    const linkedBefore = stack.cpLinks();
    await stack.restartControlPlane();
    // Require a new control-plane link. Otherwise a helper returning before replacement
    // connects could leave assertions against the old state.
    expect(stack.cpLinks()).toBe(linkedBefore + 1);

    // Reopen from the list after a fresh activity map reports the restarted control
    // plane's state.
    phone.tap('[data-back]');
    await phone.until('the restarted control plane reports the session', () => {
      const row = phone.$(`[data-model="${modelId}"]`);
      return row && row.textContent?.toLowerCase().includes('running');
    }, 20000);
    phone.openResident(modelId);
    await phone.until('the session screen is open again', () => phone.$('[data-chat]'));

    // The resident's minimum redial interval is a quarter second. This story has no
    // direct signal for reconnection, so it allows eight intervals before testing
    // successful chat. Sending before reconnection produces a not-connected
    // acknowledgement, covered separately by the killed-resident story.
    await testWindow(2000, 'eight of the resident\'s redial intervals; nothing here can see the redial itself');

    phone.typeInto('[data-chat]', 'still there');
    phone.slide('[data-send]');
    await phone.until('the model answers', () => phone.screen().includes('echo: still there'), 20000);
  });
}, 90000);

runIf('a message sent to a resident that is gone is not left looking sent, or lost', async () => {
  await story('gone', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await stack.startResident('mu');

    await phone.until('the new session appears on the list', () => phone.$(`[data-model="${modelId}"]`), 10000);
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));
    // Connect before killing so the not-connected refusal is caused by death rather than
    // a launch still in progress.
    await phone.untilTakesMessages(modelId);

    // Kill the shim without the normal Stop path, as an OOM or out-of-band kill would.
    // This deterministically reaches the same not-connected branch as a chat racing
    // launch acknowledgement: `send_to_resident` finds no entry in `self.shims`.
    //
    // Do not yield between kill and Send. Processing a new activity map would change the
    // view's mode and route the action from `onSend` to `onResume`, exercising a
    // different acknowledgement.
    stack.killResident(modelId);

    const input = phone.$('[data-chat]') as HTMLTextAreaElement;
    phone.typeInto('[data-chat]', 'are you there?');
    phone.slide('[data-send]');
    // Clear immediately as for any send, before an acknowledgement establishes failure.
    expect(input.value).toBe('');

    // A failed delivery must produce feedback. Silence after a send is indistinguishable
    // from a model still thinking.
    await phone.until(
      'the message is marked undelivered rather than sitting silent',
      () => phone.$('[data-chat-status="undelivered"]'),
      10000,
    );
    expect(phone.screen()).toContain('are you there?');

    // Restore failed text to the composer so it can be resent, rather than retaining it
    // only in the failure row.
    expect(input.value).toBe('are you there?');
    expect(phone.$('[data-send]')?.getAttribute('aria-disabled')).toBe('false');
  });
}, 60000);

// A thrown gesture handler left the draft without explaining why no send occurred.
// On link loss, report undelivered text with the existing delivery-failure line and
// retain the draft so the failed send is explained.
// Deliberate choice: do not queue the send for reconnect.
runIf('a message slid with no link says it was not delivered, keeps the words, and is not sent later', async () => {
  await story('send-no-link', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await stack.startResident('nu');
    await phone.until('the new session appears on the list', () => phone.$(`[data-model="${modelId}"]`), 10000);
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));
    await phone.untilTakesMessages(modelId);
    // Verify a reply before link loss to distinguish transport failure from a resident
    // still starting.
    phone.typeInto('[data-chat]', 'before the outage');
    phone.slide('[data-send]');
    await phone.until('the model answers while the link is up',
      () => phone.screen().includes('echo: before the outage'), 15000);

    const liveBefore = phone.connectionTransitions('live');
    phone.takeLinkDown();
    await phone.until('the app has seen its link go',
      () => phone.connectionState() !== undefined && phone.connectionState() !== 'live');

    const input = phone.$('[data-chat]') as HTMLTextAreaElement;
    phone.typeInto('[data-chat]', 'are you there?');
    phone.slide('[data-send]');
    await phone.until('the message is marked undelivered rather than sitting silent',
      () => phone.$('[data-chat-status="undelivered"]'), 10000);
    expect(phone.$('[data-chat-status="undelivered"]')?.textContent).toContain('are you there?');
    expect(phone.screen()).toContain('Not delivered — try again.');
    expect(input.value, 'the words are still in the composer').toBe('are you there?');

    // Rebuild the session shell to verify that app state retains the draft independently
    // of the textarea.
    phone.tap('[data-back]');
    await phone.until('back on the list', () => !phone.$('[data-chat]'));
    phone.openResident(modelId);
    await phone.until('the session screen is open again', () => phone.$('[data-chat]'));
    expect((phone.$('[data-chat]') as HTMLTextAreaElement).value,
      'a rebuilt composer still holds the words').toBe('are you there?');

    phone.restoreLink();
    await phone.until('the link is live again', () => phone.connectionTransitions('live') > liveBefore, 20000);
    // Complete another exchange after reconnect before checking that the offline draft
    // was not automatically delivered. Inbound workers can reorder frames, so this is an
    // observation point rather than a general FIFO guarantee.
    phone.typeInto('[data-chat]', 'after the outage');
    phone.slide('[data-send]');
    await phone.until('the model answers once the link is back',
      () => phone.screen().includes('echo: after the outage'), 15000);
    expect(phone.screen(), 'the message slid with no link was never sent on its own')
      .not.toContain('echo: are you there?');
    expect(phone.all('.tline.is-user:not(.is-undelivered)')
      .some((el) => el.textContent?.includes('are you there?'))).toBe(false);
  });
}, 90000);

/** Read the assigned id from the session screen instead of asking the server directly.
 * Stop stories must launch through the app: outside systemd, the launcher can stop only a
 * process it launched and retained a handle for. A separate `tunel-cp start` process has
 * already exited and leaves the daemon reporting nothing to stop. Production systemd
 * launch paths do not have that distinction. */
async function launchFromTheApp(phone: Phone, folder: string): Promise<string> {
  phone.tap('[data-new-resident]');
  await phone.until('the folder picker is listing', () => phone.$('[data-launch-here]'), 10000);
  phone.typeInto('[data-resident-name]', folder);
  phone.typeInto('[data-new-dir]', folder);
  phone.tap('[data-harness="claude-code"]');
  phone.tap('[data-create-launch]');
  await phone.until('the new session opens', () => phone.$('[data-chat]'), 30000);
  const modelId = phone.$('[data-session]')?.getAttribute('data-session');
  if (!modelId) throw new Error(`the launched session's screen carries no model id; it reads: ${phone.screen().slice(0, 400)}`);
  // A chat field establishes navigation but not end-to-end trace delivery. The daemon
  // spawns before publishing the launch acknowledgement, so the from-zero subscribe can
  // race the spawn. The shim may also not have connected yet, when chat is refused as not
  // connected. Wait for `running`, then require a visible message and reply.
  await phone.untilTakesMessages(modelId);
  phone.typeInto('[data-chat]', 'still there');
  phone.slide('[data-send]');
  await phone.until('the resident answers on the newly opened session',
    () => phone.screen().includes('echo: still there'), 20000);
  return modelId;
}

/** The helper reuses an occupied canonical workspace without creating another directory.
 * The shared-workspace story checks the paths actually accepted by the registry. */
async function launchIntoOccupiedWorkspace(phone: Phone, name: string): Promise<string> {
  phone.tap('[data-new-resident]');
  await phone.until('the existing workspace is listed', () => phone.$('[data-dir="alpha"]'), 10000);
  phone.tap('[data-dir="alpha"] .rowhit');
  await phone.until('the shared-workspace warning is shown', () => phone.$('[data-occupied-warning]'), 10000);
  phone.typeInto('[data-resident-name]', name);
  phone.tap('[data-harness="claude-code"]');
  phone.tap('[data-launch-here]');
  await phone.until('the second shared-workspace session opens', () => phone.$('[data-chat]'), 30000);
  const modelId = phone.$('[data-session]')?.getAttribute('data-session');
  if (!modelId) throw new Error(`the shared session has no model id; screen: ${phone.screen().slice(0, 400)}`);
  return modelId;
}

/** Observe status changes because success confirmations can disappear before a polling
 * sample. A later valid models snapshot retires resume success, and a list omitting a
 * removed row retires removal success. */
function latchStatus(phone: Phone, attr: string): { seen: string[]; stop(): void } {
  const seen: string[] = [];
  const read = (): void => {
    const value = phone.$(`[${attr}]`)?.getAttribute(attr);
    if (value && !seen.includes(value)) seen.push(value);
  };
  // Read the initial value too, since an existing result generates no new mutation.
  read();
  const watcher = new MutationObserver(read);
  watcher.observe(phone.root, { subtree: true, childList: true, attributes: true });
  // Wait for the exact acknowledgement before disconnecting the observer. Registry
  // changes can precede delivery of the corresponding control frame.
  return { seen, stop: () => watcher.disconnect() };
}

runIf('a session started from the app can be stopped and picked back up', async () => {
  await story('stop-and-pick-up', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await launchFromTheApp(phone, 'delta');

    phone.slide('[data-stop]');
    await phone.until(
      'the server confirms the stop',
      () => phone.$('[data-stop-result="stopped"]'),
      25000,
    );
    await phone.until('the stopped state reaches the phone activity map',
      () => phone.activityState(modelId) === 'stopped', 10000);
    expect(stack.registryState(modelId)).toBe('stopped');
    // Offer pick-up on the stopped session screen without requiring navigation.
    await phone.until('the session offers to be picked up', () => phone.$('[data-pick-up]'));

    // Display `resumed` from the signed acknowledgement even if activity already reports
    // Running. Only a later valid models snapshot retires the confirmation.
    const resumed = latchStatus(phone, 'data-resume-result');

    phone.tap('[data-pick-up]');
    await phone.until('the app says it is picking the session up', () => phone.$('[data-resume-status="pending"]'));
    await phone.until(
      'the phone shows the successful resume acknowledgement',
      () => phone.$('[data-resume-result="resumed"]'),
      30000,
    );
    expect(resumed.seen).toContain('resumed');
    const modelsAtAck = phone.latestModelsSequence();
    await phone.until(
      'the session is a live chat again',
      () => phone.$('[data-session][data-mode="running"]') && phone.$('[data-stop]'),
      30000,
    );
    // The shell offers Stop/chat during `Starting`, so also require the activity map and
    // registry to reach `Running`.
    await phone.until('the phone activity map confirms Running',
      () => phone.activityState(modelId) === 'running', 30000);
    await phone.until('the server registry confirms Running',
      () => stack.registryState(modelId) === 'running', 30000);

    // Only a valid activity publication after the acknowledgement retires success
    // feedback, not a snapshot already current when it arrived.
    phone.typeInto('[data-chat]', 'continue after resume');
    phone.slide('[data-send]');
    await phone.until('the resumed resident answers',
      () => phone.screen().includes('echo: continue after resume'), 20000);
    await phone.until(
      'a later models snapshot retires the successful resume status',
      () => phone.latestModelsSequence() > modelsAtAck
        && phone.$('[data-resume-result="resumed"]') === null,
      20000,
    );
    resumed.stop();

    // Require the signed resume result on screen independently of the activity-map
    // transition.
    expect(resumed.seen).toContain('resumed');
    expect(phone.$('[data-resume-result="resumed"]')).toBeNull();
  });
}, 120000);

// A current-state pill cannot show a past stop and pick-up. Render lifecycle markers
// between exchanges from different processes, preserving the interruption in replayed
// history. The lifecycle marks table and drain tests establish server transitions. This
// story verifies their path through the registry, drain, store, connection and renderer.
runIf('a session that stopped and was picked up says so in its own trace', async () => {
  await story('lifecycle-in-trace', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await launchFromTheApp(phone, 'zeta');
    // Require earlier conversation text so lifecycle markers separate real exchanges
    // rather than appear in an empty trace.
    await phone.until('the session has said something', () => phone.screen().includes('echo: still there'), 15000);

    phone.slide('[data-stop]');
    await phone.until('the server confirms the stop', () => phone.$('[data-stop-result="stopped"]'), 25000);
    await phone.until(
      'the trace says the session stopped',
      () => phone.$('[data-lifecycle="stopped"]'),
      25000,
    );

    await phone.until('the session offers to be picked up', () => phone.$('[data-pick-up]'));
    phone.tap('[data-pick-up]');
    await phone.until(
      'the session is a live chat again',
      () => phone.$('[data-session][data-mode="running"]') && phone.$('[data-stop]'),
      30000,
    );
    await phone.until(
      'the trace says the session was picked back up',
      () => phone.$('[data-lifecycle="resumed"]'),
      25000,
    );

    // Reopen to verify replay of stored lifecycle boundaries independently of live
    // rendering.
    phone.tap('[data-back]');
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));
    await phone.until(
      'both boundaries are in the replayed history',
      () => phone.$('[data-lifecycle="stopped"]') && phone.$('[data-lifecycle="resumed"]'),
      20000,
    );

    // Require earlier speech, then `stopped`, then `resumed`, preserving the event order
    // in replay.
    const lines = phone.all('[data-line]');
    const at = (attr: string): number => lines.findIndex((l) => l.getAttribute('data-lifecycle') === attr);
    const spoke = lines.findIndex((l) => (l.textContent ?? '').includes('echo: still there'));
    expect(spoke).toBeGreaterThanOrEqual(0);
    expect(at('stopped')).toBeGreaterThan(spoke);
    expect(at('resumed')).toBeGreaterThan(at('stopped'));

    // Use rules across the conversation to distinguish process boundaries from remarks.
    // Rendering them as note bubbles can make an interruption appear to be ordinary
    // conversation text.
    const stopped = phone.$('[data-lifecycle="stopped"]')!;
    expect(stopped.className).toContain('lifemark');
    expect(stopped.querySelector('.rule')).not.toBeNull();
    expect(stopped.querySelector('.tbubble')).toBeNull();
    expect(stopped.textContent).toContain('Stopped');
    // Display the transition's `state_since` as a clock time so the boundary indicates
    // when it occurred.
    expect(stopped.textContent).toMatch(/\d\d:\d\d/);
    expect(phone.$('[data-lifecycle="resumed"]')!.textContent).toContain('Resumed');
  });
}, 120000);

runIf('a half-typed message survives the session being stopped under it', async () => {
  await story('draft', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await launchFromTheApp(phone, 'epsilon');

    // Keep Send labelled consistently across the stopped-mode transition. It submits text
    // as a resume prompt, while a separate Pick up button resumes without that text.
    const sendLabel = (): string | null | undefined =>
      phone.$('[data-send] .slider-label')?.textContent;
    expect(sendLabel()).toBe('Send');

    // A stop changes available controls while a draft is present. Replacing differently
    // keyed shells with `replaceChildren()` would lose the composer and dismiss the iOS
    // keyboard.
    const shell = phone.$('[data-session]');
    const composer = phone.$('[data-chat]') as HTMLInputElement;
    const sendSlider = phone.$('[data-send]');
    phone.typeInto('[data-chat]', 'half a thought');
    phone.slide('[data-stop]');
    await phone.until('the session shows as stopped', () => phone.$('[data-pick-up]'), 25000);

    // A restored value alone could pass after composer replacement. Require the same
    // shell and composer nodes to preserve interaction state.
    expect(phone.$('[data-chat]')).toBe(composer);
    expect(phone.$('[data-session]')).toBe(shell);
    expect(composer.value).toBe('half a thought');
    expect(shell?.getAttribute('data-mode')).toBe('stopped');

    expect(phone.$('[data-send]')).toBe(sendSlider);
    expect(sendLabel()).toBe('Send');
  });
}, 120000);

runIf('a multi-line message survives the resident speaking under it', async () => {
  await story('composer-keeps-draft', async (stack) => {
    const modelId = await stack.startResident('rho');
    const phone = new Phone(stack);
    await phone.open();
    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));

    await phone.untilTakesMessages(modelId);
    // Delay the harness reply so its frame arrives while a second multiline draft is
    // being composed.
    phone.typeInto('[data-chat]', 'speak-in-a-moment');
    phone.slide('[data-send]');

    const field = phone.$('[data-chat]') as HTMLTextAreaElement;
    phone.typeInto('[data-chat]', 'first line\nsecond line\nthird line');
    expect(field.rows).toBe(3);

    // Preserve the multiline draft's expanded height as well as its text when a frame
    // arrives.
    await phone.until('the resident speaks', () => phone.screen().includes('burst-record-1'), 15000);
    const after = phone.$('[data-chat]') as HTMLTextAreaElement;
    expect(after.value).toBe('first line\nsecond line\nthird line');
    expect(after.rows).toBe(3);
  });
}, 120000);

runIf('a half-typed message survives an activity map, and another session opened over it', async () => {
  await story('draft-across-sessions', async (stack) => {
    const first = await stack.startResident('phi');
    const phone = new Phone(stack);
    await phone.open();
    await phone.until('the first session is listed', () => phone.$(`[data-model="${first}"]`), 10000);
    phone.openResident(first);
    await phone.until('the first session is open', () => phone.$('[data-chat]'));

    const shell = phone.$('[data-session]');
    const composer = phone.$('[data-chat]') as HTMLTextAreaElement;
    await phone.untilTakesMessages(first);
    phone.typeInto('[data-chat]', 'half a thought');

    // Starting another resident produces a real activity-map update while the first
    // conversation holds a draft. That update can redraw its mode, state pill and folder
    // without injected frames.
    const second = await stack.startResident('chi');
    // Wait for all launch-related maps: initial output changes `last_activity` and
    // republishes the row, scheduling more composer redraws.
    await phone.until('the map carrying the second session has arrived', () => phone.activityState(second));
    await phone.activityMapSettled();
    // A `models` frame schedules a coalesced animation-frame redraw in
    // `render-schedule.ts`. Wait for that redraw before inspecting node identity.
    await nextAnimationFrame();

    // Require the same nodes, not only restored text. Node identity is necessary for
    // preserving the iOS keyboard, though this test cannot measure the keyboard itself.
    expect(phone.$('[data-chat]')).toBe(composer);
    expect(phone.$('[data-session]')).toBe(shell);
    expect(composer.value).toBe('half a thought');

    // The second resident's row confirms that the activity map was applied while the
    // draft was open.
    phone.tap('[data-back]');
    expect(phone.$(`[data-model="${second}"]`)).not.toBeNull();

    // Key drafts by the session owning the textarea, not the session being opened.
    // Otherwise reading the old composer during navigation can assign its text to the
    // next session. Clearing the root in other views must not be the only protection.
    phone.openResident(second);
    await phone.until('the second session is open', () => phone.$(`[data-session="${second}"]`), 10000);
    expect((phone.$('[data-chat]') as HTMLTextAreaElement).value).toBe('');

    // Reopening creates a new composer, so restored text must come from app state updated
    // while typing.
    phone.tap('[data-back]');
    await phone.until('the list is back', () => phone.$(`[data-model="${first}"]`), 10000);
    phone.openResident(first);
    await phone.until('the first session is open again', () => phone.$(`[data-session="${first}"]`), 10000);
    const reopened = phone.$('[data-chat]') as HTMLTextAreaElement;
    expect(reopened).not.toBe(composer);
    expect(reopened.value).toBe('half a thought');
    // A restored draft must enable Send without requiring another edit.
    expect(phone.$('[data-send]')?.getAttribute('aria-disabled')).toBe('false');
  });
}, 120000);

runIf('a session that is finished with is removed, and the folder is not', async () => {
  await story('remove', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    // Leave another resident running to detect accidental removal of all residents rather
    // than only the requested one.
    const running = await stack.startResident('kappa');

    const modelId = await launchFromTheApp(phone, 'iota');

    // Stop before removal because the server refuses to remove a live resident.
    phone.slide('[data-stop]');
    await phone.until('the server confirms the stop', () => phone.$('[data-stop-result="stopped"]'), 25000);
    // Header removal eligibility comes from the current activity row, not the stop
    // acknowledgement alone.
    await phone.until('the stopped session gets its accessible header Remove action',
      () => phone.$('[data-session-remove]'), 10000);
    expect(phone.$('[data-session-remove]')?.getAttribute('aria-label')).toBe('Remove iota');
    expect(phone.$('[data-edit]')).toBeNull();

    phone.tap('[data-session-remove]');
    await phone.until('the confirmation is up', () => phone.$('[data-confirm-forget]'));
    // Require the confirmation to use the server-reported directory and preserve the
    // files reassurance.
    expect(phone.$('[data-confirm-forget]')?.textContent).toContain('iota');
    expect(phone.$('[data-confirm-forget]')?.textContent).toContain('files are untouched');

    // Link loss must disarm removal in the model and withdraw both the header action and
    // open confirmation.
    phone.dropLink();
    await phone.until('the link loss withdraws the header action', () => !phone.$('[data-session-remove]'));
    expect(phone.$('[data-confirm-forget]')).toBeNull();

    await phone.until('the live link restores the eligible header action',
      () => phone.$('[data-session-remove]'), 20000);
    // After reconnect, require a fresh tap to reopen confirmation rather than merely
    // revealing the old one.
    expect(phone.$('[data-confirm-forget]')).toBeNull();
    phone.tap('[data-session-remove]');
    await phone.until('the confirmation is up again', () => phone.$('[data-confirm-forget]'));

    phone.tap('[data-confirm-yes]');
    // Check both the registry removal and the later activity map that withdraws the
    // header action.
    await phone.until('the session is retired by the server', () => stack.registryState(modelId) === 'absent', 25000);
    await phone.until('the header action is gone with its row', () => !phone.$('[data-session-remove]'), 10000);
    expect(phone.$('[data-confirm-forget]')).toBeNull();
    phone.tap('[data-back]');
    await phone.until('the other resident remains on the workspace landing',
      () => phone.$(`[data-resident-open="${running}"]`), 10000);
    expect(phone.$(`[data-resident-open="${modelId}"]`)).toBeNull();

    expect(existsSync(path.join(stack.dir, 'work', 'iota'))).toBe(true);

    // Verify persistence across a control-plane restart by registering another session
    // and reading its fresh activity map. An already absent row alone would pass if the
    // replacement never started. The map rereads the registry from disk, exposing removal
    // applied only in memory.
    const linkedBefore = stack.cpLinks();
    await stack.restartControlPlane();
    // Require a replacement link before testing restart persistence.
    expect(stack.cpLinks()).toBe(linkedBefore + 1);

    const afterRestart = await stack.startResident('lambda');
    await phone.until('the restarted control plane publishes what it has',
      () => phone.$(`[data-model="${afterRestart}"]`), 20000);
    expect(phone.$(`[data-model="${modelId}"]`)).toBeNull();
    expect(phone.$(`[data-model="${running}"]`)).toBeTruthy();
  });
}, 120000);

/** Check for an observable DOM change after interaction, beyond a present control and an
 * invoked handler. Four inert controls previously passed those unit-level checks.
 * Geometry and touch size still require browser tests. */
async function changesTheScreen(phone: Phone, selector: string, act: () => void): Promise<boolean> {
  const before = phone.root.innerHTML;
  act();
  try {
    await phone.until(`${selector} changed the screen`, () => phone.root.innerHTML !== before, 3000);
    return true;
  } catch {
    return false;
  }
}

const tapChangesTheScreen = (phone: Phone, selector: string): Promise<boolean> =>
  changesTheScreen(phone, selector, () => phone.tap(selector));

/** Check visible changes after sliding too. Handler invocation alone would not detect an
 * inert Send or Stop control. */
const slideChangesTheScreen = (phone: Phone, selector: string): Promise<boolean> =>
  changesTheScreen(phone, selector, () => phone.slide(selector));

runIf('every control does something you can see', async () => {
  await story('taps', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await stack.startResident('zeta');
    await phone.until('the session appears on the list', () => phone.$(`[data-model="${modelId}"]`), 10000);

    // The bell updates only after the daemon stores this device's choice and returns its
    // complete set. An `on` bell therefore establishes a completed request, rather than
    // an optimistic local update.
    const bell = () => phone.$(`[data-model="${modelId}"] [data-bell]`)?.getAttribute('data-bell');
    // Require opt-in per resident to avoid enabling alerts for every resident by default.
    expect(bell()).toBe('off');
    phone.tap(`[data-model="${modelId}"] [data-bell]`);
    await phone.until('the server confirms the session may wake this phone', () => bell() === 'on');
    // jsdom has no `PushManager`, as an iPhone tab outside the Home Screen installation
    // does not. Enabled routing alone cannot receive alerts, so display the notifications
    // warning instead of leaving a lit bell unexplained.
    expect(phone.$('[data-alerts-blocked]')).toBeTruthy();
    expect(phone.$('[data-alerts-blocked]')?.textContent).toContain('Alerts are off. To turn them on allow notifications.');

    // Require the second tap to disable routing, verifying both toggle directions.
    phone.tap(`[data-model="${modelId}"] [data-bell]`);
    await phone.until('the server confirms it may not', () => bell() === 'off');
    // Hide the warning when no session is opted in.
    expect(phone.$('[data-alerts-blocked]')).toBeNull();

    expect(await tapChangesTheScreen(phone, '[data-new-resident]')).toBe(true);
    await phone.until('the folder picker is listing', () => phone.$('[data-launch-here]'), 10000);

    // Expose missing-folder state by disabling Create & launch, then enable it when a
    // folder is supplied. A visually unchanged inert control would conceal the
    // prerequisite.
    expect((phone.$('[data-create-launch]') as HTMLButtonElement).disabled).toBe(true);
    phone.tap('[data-harness="claude-code"]');
    expect((phone.$('[data-create-launch]') as HTMLButtonElement).disabled).toBe(true);
    phone.typeInto('[data-resident-name]', 'eta');
    expect((phone.$('[data-create-launch]') as HTMLButtonElement).disabled).toBe(true);
    phone.typeInto('[data-new-dir]', 'eta');
    expect((phone.$('[data-create-launch]') as HTMLButtonElement).disabled).toBe(false);

    expect(await tapChangesTheScreen(phone, '[data-close-browser]')).toBe(true);
    await phone.until('the workspace landing is back', () => phone.$('[data-new-resident]'));

    expect(await tapChangesTheScreen(phone, `[data-model="${modelId}"] .rowhit`)).toBe(true);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));

    // Disable Send for an empty composer. The slider exposes this through
    // `aria-disabled`, since it is not a native button.
    expect(phone.$('[data-send]')?.getAttribute('aria-disabled')).toBe('true');
    await phone.untilTakesMessages(modelId);
    phone.typeInto('[data-chat]', 'anyone home');
    expect(phone.$('[data-send]')?.getAttribute('aria-disabled')).toBe('false');
    expect(await slideChangesTheScreen(phone, '[data-send]')).toBe(true);

    // A product race first reproduced here when the fake harness began emitting `init`
    // per turn: a buffered `init` became `SessionStarted` and then `HarnessSpoke`,
    // promoting `Stopped` back to `Running` after a stop. The current `promote_if_fresh`
    // guard covers this race by rejecting stale connections, as checked in
    // `stale_connection.rs` and `stop.rs`. Finishing the turn first is retained only to
    // isolate Stop's visible effect in this control-interaction story.
    await phone.until('the turn this story started has finished',
      () => phone.screen().includes('echo: anyone home'), 20000);

    expect(await slideChangesTheScreen(phone, '[data-stop]')).toBe(true);
    await phone.until('the session shows as stopped', () => phone.$('[data-pick-up]'), 25000);
    expect(await tapChangesTheScreen(phone, '[data-back]')).toBe(true);
  });
}, 120000);

runIf('a session\'s notifications are remembered by the server, not the screen', async () => {
  await story('bell', async (stack) => {
    // Use separate device identities and enrolment tokens to verify server-side
    // per-device state.
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await stack.startResident('iota');
    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);

    expect(phone.$(`[data-model="${modelId}"] [data-bell]`)?.getAttribute('data-bell')).toBe('off');
    phone.tap(`[data-model="${modelId}"] [data-bell]`);
    await phone.until('the server confirms the bell is on',
      () => phone.$(`[data-model="${modelId}"] [data-bell]`)?.getAttribute('data-bell') === 'on', 10000);

    // Require the same session to exist on the second device before checking its
    // unselected bell. Otherwise an absent row could pass without establishing per-device
    // opt-in.
    const second = new Phone(stack);
    await second.open();
    await second.until('the session is listed', () => second.$(`[data-model="${modelId}"]`), 10000);
    expect(second.$(`[data-model="${modelId}"] [data-bell]`)?.getAttribute('data-bell')).toBe('off');

    // Opt the second phone into a different resident to check positive routing. Its
    // returned `notify_state` must still exclude the first phone's choice. A
    // registry-wide response would enable both.
    const secondModelId = await stack.startResident('mu');
    await second.until('the second session is listed', () => second.$(`[data-model="${secondModelId}"]`), 10000);
    second.tap(`[data-model="${secondModelId}"] [data-bell]`);
    await second.until('the server confirms the second phone\'s own bell',
      () => second.$(`[data-model="${secondModelId}"] [data-bell]`)?.getAttribute('data-bell') === 'on', 10000);
    expect(second.$(`[data-model="${modelId}"] [data-bell]`)?.getAttribute('data-bell')).toBe('off');

    // The first phone's choice must remain enabled when the second device changes its own
    // set.
    expect(phone.$(`[data-model="${modelId}"] [data-bell]`)?.getAttribute('data-bell')).toBe('on');
  });
}, 120000);

// A changed shared-folder label can pass view tests even while the daemon refuses the
// launch. Tap through the real picker and verify a distinct resident launches beside the
// existing one.
runIf('a folder shared with a resident launches beside it without a consent tick', async () => {
  await story('occupied-folder', async (stack) => {
    const modelId = await stack.startResident('alpha');
    const phone = new Phone(stack);
    await phone.open();
    await phone.until('the running session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);

    phone.tap('[data-new-resident]');
    await phone.until('the root lists alpha', () => phone.$('[data-dir="alpha"]'), 10000);
    phone.tap('[data-dir="alpha"] .rowhit');
    await phone.until('the shared-workspace warning is shown',
      () => phone.$('[data-occupied-warning]'), 10000);
    phone.typeInto('[data-resident-name]', 'alpha-shared');
    phone.tap('[data-harness="claude-code"]');
    expect(phone.$('[data-overwrite-acceptance]'), 'no consent tick stands between the operator and the launch').toBeNull();
    expect((phone.$('[data-launch-here]') as HTMLButtonElement).disabled,
      'a harness is all the final action needs beside another resident').toBe(false);
    phone.tap('[data-launch-here]');
    await phone.until('the shared-directory resident opens', () => phone.$('[data-chat]'), 30000);
    expect(phone.$('[data-session]')?.getAttribute('data-session')).not.toBe(modelId);
  });
}, 60000);

// The phone's placeholder predicts a free name, but only the server assigns it. Read the
// published name after launch to verify folder-based naming and the next available
// number.
runIf('a nameless launch beside a resident named after its folder is called "<folder> 2"', async () => {
  await story('nameless-second', async (stack) => {
    // Leave the desk launch unnamed so the registry assigns the folder's basename.
    const firstId = await stack.startResident('rho');
    const phone = new Phone(stack);
    await phone.open();
    await phone.until('the first resident is listed as its folder',
      () => phone.$(`[data-resident-open="${firstId}"]`)?.textContent === 'rho', 10000);

    phone.tap('[data-new-resident]');
    await phone.until('the root lists rho', () => phone.$('[data-dir="rho"]'), 10000);
    phone.tap('[data-dir="rho"] .rowhit');
    await phone.until('the shared-workspace warning is shown', () => phone.$('[data-occupied-warning]'), 10000);
    const nameField = phone.$('[data-resident-name]') as HTMLInputElement;
    expect(nameField.value, 'the name is left empty').toBe('');
    expect(nameField.placeholder).toBe('rho 2');
    expect(phone.$('[data-resident-name-hint]')?.textContent).toBe('Leave empty to use “rho 2”.');
    phone.tap('[data-harness="claude-code"]');
    phone.tap('[data-launch-here]');
    await phone.until('the second session opens', () => phone.$('[data-chat]'), 30000);
    const secondId = phone.$('[data-session]')?.getAttribute('data-session');
    if (!secondId) throw new Error('the second session has no server-assigned id');
    expect(secondId).not.toBe(firstId);

    phone.tap('[data-back]');
    await phone.until('the server names the second resident "rho 2"',
      () => phone.$(`[data-resident-open="${secondId}"]`)?.textContent === 'rho 2', 10000);
    expect(phone.$(`[data-resident-open="${firstId}"]`)?.textContent, 'the first keeps its name').toBe('rho');
  });
}, 60000);

runIf('shared workspace mixed bulk removal leaves files untouched', async () => {
  await story('t22-bulk', async (stack) => {
    const firstId = await stack.startResident('alpha');
    const workFile = path.join(stack.dir, 'work', 'alpha', 'ordinary-work.txt');
    const originalWork = Buffer.from('ordinary work remains byte-for-byte unchanged\n');
    writeFileSync(workFile, originalWork);

    const phone = new Phone(stack);
    await phone.open();
    await phone.until('the original resident is listed', () => phone.$(`[data-model="${firstId}"]`), 10000);
    const secondId = await launchIntoOccupiedWorkspace(phone, 'shared-two');
    phone.tap('[data-back]');
    await phone.until('the workspace landing is visible again', () => phone.$('[data-workspaces-shell]'), 10000);
    const thirdId = await launchIntoOccupiedWorkspace(phone, 'shared-three');
    phone.tap('[data-back]');
    // List all residents directly on the landing instead of hiding them behind another
    // workspace page.
    await phone.until('all three residents are listed on the landing', () =>
      [firstId, secondId, thirdId].every((id) => phone.$(`[data-resident-open="${id}"]`)), 10000);
    expect(phone.$('[data-open-workspace]'), 'no card folds its residents behind a tap').toBeNull();

    const registryPath = path.join(stack.dir, 'residents.json');
    const records = (): Record<string, { dir?: string; session_id?: string }> =>
      JSON.parse(readFileSync(registryPath, 'utf8')) as Record<string, { dir?: string; session_id?: string }>;
    const directory = path.join(stack.dir, 'work', 'alpha');
    expect(records()[firstId]?.dir).toBe(directory);
    expect(records()[secondId]?.dir).toBe(directory);
    expect(records()[thirdId]?.dir).toBe(directory);
    expect(new Set([firstId, secondId, thirdId].map((id) => records()[id]?.session_id)).size)
      .toBe(3);

    // Both stopped records are state-eligible, but a terminal holds the second
    // transcript. Remove the first and refuse the second without altering its registry
    // record or terminal transcript.
    phone.openResident(firstId);
    await phone.until('the first session exposes its Stop control', () => phone.$('[data-stop]'));
    phone.slide('[data-stop]');
    await phone.until('the first resident is authoritatively stopped', () => stack.registryState(firstId) === 'stopped', 20000);
    await phone.until('the phone has the first resident\'s stopped projection', () => phone.activityState(firstId) === 'stopped', 10000);
    phone.tap('[data-back]');
    await phone.until('the landing returns', () => phone.$('[data-workspaces-shell]'));

    phone.openResident(secondId);
    await phone.until('the second session exposes its Stop control', () => phone.$('[data-stop]'));
    phone.slide('[data-stop]');
    await phone.until('the second resident is authoritatively stopped', () => stack.registryState(secondId) === 'stopped', 20000);
    await phone.until('the phone has the second resident\'s stopped projection', () => phone.activityState(secondId) === 'stopped', 10000);
    phone.tap('[data-back]');
    await phone.until('the landing returns again', () => phone.$('[data-workspaces-shell]'));
    const sessionId = records()[secondId]?.session_id;
    if (!sessionId) throw new Error(`stopped resident ${secondId} has no harness session id`);
    const terminal = spawn(FAKE_HARNESS, ['--resume', sessionId, '--hold-open'], { stdio: 'ignore' });

    try {
      phone.tap('[data-edit-residents]');
      await phone.until('bulk selection is active', () => phone.$('[data-bulk-select]'));
      // With no selection, Cancel exits edit mode. Selecting a resident changes it to
      // Remove.
      expect(phone.$('[data-forget-many]')?.textContent).toBe('Cancel');
      phone.tap('[data-forget-many]');
      await phone.until('Cancel leaves the selection', () => phone.$('[data-bulk-select]') === null, 5000);
      expect(phone.$('[data-bulk-confirmation]')).toBeNull();
      phone.tap('[data-edit-residents]');
      await phone.until('bulk selection is active again', () => phone.$('[data-bulk-select]'));
      phone.tap(`[data-bulk-select="${firstId}"]`);
      expect(phone.$('[data-forget-many]')?.textContent).toBe('Remove (1)');
      phone.tap(`[data-bulk-select="${secondId}"]`);
      phone.tap('[data-forget-many]');
      await phone.until('the plural removal confirmation is visible', () => phone.$('[data-bulk-confirmation]'));
      expect(phone.$('[data-bulk-confirmation]')?.textContent).toContain('Remove 2 residents?');
      phone.tap('[data-bulk-confirm-send]');
      // Confirmation exits edit mode immediately. A later mixed-result refusal must
      // appear as one landing line naming the retained resident.
      await phone.until('edit mode closes on confirm', () => phone.$('[data-bulk-select]') === null, 5000);
      await phone.until('the server returns a mixed bulk result',
        () => phone.$('[data-bulk-outcome]')?.textContent?.includes('1 not removed'), 25000);

      expect(phone.$('[data-bulk-outcome]')?.textContent)
        .toContain('1 not removed: shared-two is open in a terminal.');
      expect(phone.$('[data-bulk-status]'), 'no in-edit status line survives the exit').toBeNull();
      expect(phone.$(`[data-model="${secondId}"]`), 'the refused resident is still listed').toBeTruthy();
      const bulkAck = phone.frames('control').filter((frame) => frame.type === 'forget_many_ack').at(-1);
      expect(bulkAck?.body).toMatchObject({ results: expect.arrayContaining([
        { model_id: firstId, result: 'forgotten' },
        { model_id: secondId, result: 'in-use' },
      ]) });
      expect(stack.registryState(firstId)).toBe('absent');
      expect(stack.registryState(secondId)).toBe('stopped');
      expect(stack.registryState(thirdId)).toBe('running');
      expect(existsSync(directory)).toBe(true);
      expect(readFileSync(workFile).equals(originalWork)).toBe(true);
    } finally {
      terminal.kill('SIGKILL');
    }
  });
}, 180000);

runIf('production Spawn creates an independent child without registry edits', async () => {
  await story('t22', async (stack) => {
    const directory = path.join(stack.dir, 'work', 'alpha');
    const childDirectory = path.join(directory, 'delegated-child');
    const childWorkFile = path.join(childDirectory, 'child-owned.txt');
    const grantDirectory = path.join(stack.dir, 'work', 'mr-grant-root');
    const originalWork = Buffer.from('work remains user-owned after either conversation is removed\n');
    const originalChildWork = Buffer.from('independent child work remains user-owned too\n');
    const originalGrantWork = Buffer.from('approved root contains user-owned bytes\n');
    const workFile = path.join(directory, 'ordinary-work.txt');
    const grantWorkFile = path.join(grantDirectory, 'ordinary-work.txt');

    const phone = new Phone(stack);
    await phone.open();
    phone.tap('[data-new-resident]');
    await phone.until('the owner folder picker opens', () => phone.$('[data-launch-here]'), 10000);
    phone.typeInto('[data-resident-name]', 'alpha');
    phone.typeInto('[data-new-dir]', 'alpha');
    (phone.$('[data-coordinator]') as HTMLInputElement).click();
    phone.tap('[data-harness="codex"]');
    phone.tap('[data-create-launch]');
    await phone.until('the Codex coordinator conversation opens', () => phone.$('[data-chat]'), 30000);
    const ownerId = phone.$('[data-session]')?.getAttribute('data-session');
    if (!ownerId) throw new Error('the Codex coordinator conversation has no server-assigned id');
    mkdirSync(childDirectory, { recursive: true });
    mkdirSync(grantDirectory, { recursive: true });
    writeFileSync(workFile, originalWork);
    writeFileSync(childWorkFile, originalChildWork);
    writeFileSync(grantWorkFile, originalGrantWork);
    const registryPath = path.join(stack.dir, 'residents.json');
    const records = (): Record<string, Record<string, any>> =>
      JSON.parse(readFileSync(registryPath, 'utf8')) as Record<string, Record<string, any>>;

    await phone.untilTakesMessages(ownerId);
    phone.typeInto('[data-chat]', 'fixture relay readiness');
    phone.slide('[data-send]');
    await phone.until('the newly launched Codex resident answers before the non-idempotent Spawn call',
      () => phone.screen().includes('echo: fixture relay readiness'), 20000);

    await phone.until('the coordinator registers the exact current launch authority', () => {
      const authority = records()[ownerId]?.execution?.authority;
      return authority?.launch_generation
        && authority.effective_generation === authority.launch_generation
        && authority.effective?.revision === authority.launch_policy?.revision
        ? true
        : false;
    }, 5000);
    const registeredOwner = records()[ownerId]?.execution?.authority;
    if (!registeredOwner?.effective) throw new Error('the owner has no matching effective authority');
    expect(registeredOwner.effective.sandbox).toEqual({ kind: 'unrestricted' });

    phone.typeInto('[data-chat]', 'fixture:spawn-child');
    phone.slide('[data-send]');
    await phone.until('the fake Codex reports its Spawn result', () => phone.screen().includes('fixture spawn result'), 30000);

    const childId = await until('production Spawn registers a running child beneath the Codex owner', () => {
      const child = Object.values(records()).find((row) => row.name === 'delegated-child'
        && row.parent_id === ownerId && row.origin === 'tunel-spawned'
        && row.dir === childDirectory && row.state === 'running'
        && typeof row.session_id === 'string');
      return typeof child?.model_id === 'string' ? child.model_id : undefined;
    }, 30000);
    const before = records();
    expect(before[ownerId]?.dir).toBe(directory);
    expect(before[childId]?.parent_id).toBe(ownerId);
    expect(before[childId]?.origin).toBe('tunel-spawned');
    expect(before[ownerId]?.unit).not.toBe(before[childId]?.unit);
    expect(before[ownerId]?.session_id).not.toBe(before[childId]?.session_id);

    // Claude provides no read confirmation, so the two sends must report `delivered`
    // immediately before the reply to the Codex coordinator. Waiting for
    // `MESSAGE_OUTCOME_DEADLINE` (20 s) on each send would exceed this test's bound. The
    // fake coordinator rejects other outcomes.
    const roundtripStarted = Date.now();
    phone.typeInto('[data-chat]', 'fixture:coordinator-roundtrip');
    phone.slide('[data-send]');
    await phone.until('the coordinator receives a correlated resident reply',
      () => phone.screen().includes('fixture coordinator exchange='), 10000);
    expect(Date.now() - roundtripStarted).toBeLessThan(10000);
    // Group final text by message id independently of row count, which is checked
    // separately.
    const deliveryLines = (stage: string) => {
      const byMessage = new Map<string, Set<string | null | undefined>>();
      for (const row of phone.all(`[data-coordinator-stage="${stage}"]`)) {
        const id = row.getAttribute('data-coordinator-message') ?? '';
        if (!byMessage.has(id)) byMessage.set(id, new Set());
        byMessage.get(id)!.add(row.querySelector('.coordinator-delivery')?.textContent);
      }
      return [...byMessage.values()].map((lines) => [...lines]);
    };
    await phone.until('both sends to the Claude child read Delivered on the coordinator',
      () => deliveryLines('delivered').length === 2, 10000);
    expect(deliveryLines('delivered')).toEqual([['Delivered'], ['Delivered']]);
    await phone.until('the Codex coordinator confirms the reply it was handed',
      () => deliveryLines('harness-accepted').length === 1, 10000);
    expect(deliveryLines('harness-accepted')).toEqual([['Received']]);
    expect(phone.all('[data-coordinator-stage="unknown"]')).toHaveLength(0);
    // The store contains a record for every delivery stage under one message id. Render
    // only one row per message with its final stage, including both sends and the reply.
    const rowsPerMessage = new Map<string, number>();
    for (const row of phone.all('[data-coordinator-message]')) {
      const id = row.getAttribute('data-coordinator-message') ?? '';
      rowsPerMessage.set(id, (rowsPerMessage.get(id) ?? 0) + 1);
    }
    expect(rowsPerMessage.size).toBe(3);
    expect([...rowsPerMessage.entries()].filter(([, count]) => count !== 1)).toEqual([]);
    expect(phone.all('[data-coordinator-envelope]')).toHaveLength(0);
    expect(phone.screen()).not.toContain('Inspect message envelope');

    phone.typeInto('[data-chat]', 'fixture:request-access');
    phone.slide('[data-send]');
    await phone.until('the real write-access request reaches its phone approval card',
      () => phone.$('[data-write-grant]'), 15000);

    const grantCard = phone.$('[data-write-grant]');
    expect(grantCard?.querySelector('[data-write-grant-root]')?.textContent).toContain(grantDirectory);
    expect(grantCard?.querySelector('[data-write-grant-reason]')?.textContent)
      .toContain('Fixture deterministic write-access registration test');
    const approval = grantCard?.closest('[data-approval]');
    const requestId = approval?.getAttribute('data-approval');
    if (!requestId?.startsWith('grant-')) throw new Error('write-grant card has no durable operation identity');
    const operationId = requestId.slice('grant-'.length);
    const grantStorePath = path.join(stack.dir, 'traces', 'control', 'write-grants.json');
    const registrationGatePath = path.join(stack.dir, 'mr-codex-registration-gate');
    const registrationGateWaitingPath = `${registrationGatePath}.waiting`;
    const grantOperation = (): Record<string, any> => {
      const saved = JSON.parse(readFileSync(grantStorePath, 'utf8')) as { operations: Record<string, Record<string, any>> };
      const operation = saved.operations[operationId];
      if (!operation) throw new Error(`write-grant operation ${operationId} is absent from its durable store`);
      return operation;
    };

    // Hold the replacement before thread-registration response until the file barrier
    // opens. Without the barrier, the operation could reach `effective` before the test
    // inspects `awaiting-registration`, invalidating the boundary check.
    writeFileSync(registrationGatePath, 'hold\n');
    phone.tap(`[data-approval="${requestId}"] [data-approve]`);
    await until('the approved grant reaches its registration boundary',
      () => existsSync(grantStorePath) && grantOperation().phase === 'awaiting-registration' ? true : undefined, 30000);
    await until('the fake replacement reaches its held thread-registration gate',
      () => existsSync(registrationGateWaitingPath) ? true : undefined, 10000);

    const awaiting = grantOperation();
    await until('the replacement generation is reserved but not effective', () => {
      const authority = records()[ownerId]?.execution?.authority;
      return authority?.launch_generation === awaiting.replacement_generation
        && authority.effective_generation !== awaiting.replacement_generation
        && authority.effective == null
        ? true
        : undefined;
    }, 10000);
    await until('the phone labels the unregistered grant outcome unknown',
      () => phone.$(`[data-grant-phase="awaiting-registration"][data-grant-operation="${operationId}"]`), 10000);
    expect(phone.$(`[data-grant-phase="awaiting-registration"][data-grant-operation="${operationId}"] [data-grant-phase-copy]`)
      ?.textContent).toContain('authority outcome unknown');

    await stack.restartControlPlane();
    await until('the durable awaiting-registration grant survives control-plane restart',
      () => grantOperation().phase === 'awaiting-registration' ? true : undefined, 10000);
    const afterRestart = records()[ownerId]?.execution?.authority;
    expect(afterRestart?.launch_generation).toBe(awaiting.replacement_generation);
    expect(afterRestart?.effective_generation).not.toBe(awaiting.replacement_generation);
    expect(afterRestart?.effective).toBeNull();

    writeFileSync(registrationGatePath, 'open\n');
    await until('matching generation and revision registration makes the grant effective', () => {
      const operation = grantOperation();
      const authority = records()[ownerId]?.execution?.authority;
      return operation.phase === 'effective'
        && authority?.effective_generation === operation.replacement_generation
        && authority.effective?.revision === operation.desired_revision
        ? true
        : undefined;
    }, 30000);
    await until('the phone receives the effective grant projection',
      () => phone.$(`[data-grant-outcome="effective"][data-grant-operation="${operationId}"]`), 15000);
    expect(readFileSync(workFile).equals(originalWork)).toBe(true);
    expect(readFileSync(grantWorkFile).equals(originalGrantWork)).toBe(true);

    // Two conversation buttons were both labelled Spawned: one opened the list of all
    // sub-agents, the other the single child that counted.
    // Distinguish the child-specific outcome link from the Spawned-pane tab by naming the
    // child. Two bare Spawned controls previously navigated to different destinations.
    // Require the outcome link to open exactly that child.
    await phone.until('the spawn outcome link is named for the child',
      () => phone.$(`[data-tail] [data-open-spawned-child="${childId}"]`)?.textContent === 'Open delegated-child', 10000);
    expect(phone.all('[data-tail] button').filter((button) => button.textContent?.trim() === 'Spawned')).toHaveLength(0);
    phone.tap(`[data-tail] [data-open-spawned-child="${childId}"]`);
    await phone.until('the typed link opens exactly that child', () => phone.$(`[data-session="${childId}"]`), 10000);
    expect(phone.$('[data-back]')?.textContent).toBe('Spawned');
    // The child's view of the same three messages must also contain one row per message:
    // two received and one sent.
    const childRowsPerMessage = () => {
      const counts = new Map<string, number>();
      for (const row of phone.all(`[data-session="${childId}"] [data-coordinator-message]`)) {
        const id = row.getAttribute('data-coordinator-message') ?? '';
        counts.set(id, (counts.get(id) ?? 0) + 1);
      }
      return counts;
    };
    await phone.until('the child conversation shows the three coordinator messages',
      () => childRowsPerMessage().size === 3, 10000);
    expect([...childRowsPerMessage().entries()].filter(([, count]) => count !== 1)).toEqual([]);
    expect(phone.all('[data-coordinator-envelope]')).toHaveLength(0);
    phone.tap('[data-back]');
    await phone.until('Back from the child lands on the owner Spawned pane',
      () => phone.$(`[data-session="${ownerId}"] [data-session-pane="spawned"][aria-selected="true"]`), 10000);
    expect(phone.$(`[data-session="${ownerId}"] [data-tail]`)?.hasAttribute('hidden')).toBe(true);
    phone.tap('[data-session-pane="conversation"]');
    await phone.until('Conversation returns with its tail shown',
      () => phone.$(`[data-session="${ownerId}"] [data-tail]`)?.hasAttribute('hidden') === false, 10000);

    phone.tap('[data-back]');
    await phone.until('the coordinator workspace landing returns', () => phone.$('[data-workspaces-shell]'), 10000);
    phone.openResident(ownerId);
    await phone.until('the owner has its Spawned tab', () => phone.$('[data-session-pane="spawned"]'), 10000);
    phone.tap('[data-session-pane="spawned"]');
    await phone.until('the production child appears below its owner', () => phone.$(`[data-open-spawned-child="${childId}"]`), 10000);
    phone.tap(`[data-open-spawned-child="${childId}"]`);
    await phone.until('the child trace is open', () => phone.$(`[data-session="${childId}"]`), 10000);

    const childReadyDeadline = Date.now() + 20000;
    let childReady = false;
    let childReadyAttempt = 0;
    while (!childReady) {
      const probe = `fixture child relay readiness ${++childReadyAttempt}`;
      phone.typeInto('[data-chat]', probe);
      phone.slide('[data-send]');
      try {
        await phone.until('the independent child has reconnected after control-plane restart',
          () => phone.screen().includes(`echo: ${probe}`), 2000);
        childReady = true;
      } catch (error) {
        if (Date.now() >= childReadyDeadline) throw error;
      }
    }

    phone.typeInto('[data-chat]', 'fixture child-only trace marker');
    phone.slide('[data-send]');
    await phone.until('the independent child returns its own trace', () => phone.screen().includes('echo: fixture child-only trace marker'), 15000);
    const ownerTrace = phone.frames(`trace/${ownerId}`).map((frame) => JSON.stringify(frame.body)).join('\n');
    const childTrace = phone.frames(`trace/${childId}`).map((frame) => JSON.stringify(frame.body)).join('\n');
    expect(childTrace).toContain('fixture child-only trace marker');
    expect(ownerTrace).not.toContain('fixture child-only trace marker');
    expect(ownerTrace).toContain('fixture coordinator exchange=');
    expect(childTrace).toContain('Fixture reply to exchange ');
    const exchangeId = /fixture coordinator exchange=([A-Za-z0-9-]+)/.exec(ownerTrace)?.[1];
    expect(exchangeId).toBeTruthy();
    expect(childTrace).toContain(exchangeId!);
    expect(ownerTrace).toContain(exchangeId!);
    expect(existsSync(directory)).toBe(true);
    expect(existsSync(childDirectory)).toBe(true);
    expect(readFileSync(workFile).equals(originalWork)).toBe(true);
    expect(readFileSync(childWorkFile).equals(originalChildWork)).toBe(true);
    expect(readFileSync(grantWorkFile).equals(originalGrantWork)).toBe(true);

    // Hard Stop applies only to the coordinator's execution unit. The child was created
    // through production `launch_resident`, so continued work after the owner's confirmed
    // stop verifies independence without registry fixture edits.
    phone.tap('[data-back]');
    await phone.until('navigation returns to the owner Spawned pane',
      () => phone.$(`[data-open-spawned-child="${childId}"]`), 10000);
    phone.tap('[data-session-pane="conversation"]');
    await phone.until("the owner's Stop control is present", () => phone.$('[data-stop]'), 10000);
    phone.slide('[data-stop]');
    await phone.until('the owner is positively stopped', () => stack.registryState(ownerId) === 'stopped', 20000);
    await phone.until('the independent spawned child remains running', () => stack.registryState(childId) === 'running', 10000);

    phone.tap('[data-session-pane="spawned"]');
    await phone.until('the still-running child remains reachable',
      () => phone.$(`[data-open-spawned-child="${childId}"]`), 10000);
    phone.tap(`[data-open-spawned-child="${childId}"]`);
    await phone.until('the surviving child conversation reopens', () => phone.$(`[data-session="${childId}"]`), 10000);
    const survivalProbe = 'fixture child survives parent hard Stop';
    phone.typeInto('[data-chat]', survivalProbe);
    phone.slide('[data-send]');
    await phone.until('the independent child still accepts messages after owner Stop',
      () => phone.screen().includes(`echo: ${survivalProbe}`), 15000);
    expect(stack.registryState(ownerId)).toBe('stopped');
    expect(stack.registryState(childId)).toBe('running');
    expect(readFileSync(workFile).equals(originalWork)).toBe(true);
    expect(readFileSync(childWorkFile).equals(originalChildWork)).toBe(true);
    expect(readFileSync(grantWorkFile).equals(originalGrantWork)).toBe(true);
  }, { syntheticMcp: true });
}, 180000);

runIf('the breadcrumb survives browsing into a folder that has just vanished', async () => {
  await story('vanished-folder', async (stack) => {
    // Use two nested levels to verify preservation of the full breadcrumb trail.
    const workDir = path.join(stack.dir, 'work');
    mkdirSync(path.join(workDir, 'alpha', 'beta'), { recursive: true });

    const phone = new Phone(stack);
    await phone.open();
    const crumbLabels = () => phone.all('[data-crumb]').map((c) => c.textContent);

    phone.tap('[data-new-resident]');
    await phone.until('the root lists alpha', () => phone.$('[data-dir="alpha"]'), 10000);

    phone.tap('[data-dir="alpha"] .rowhit');
    await phone.until('alpha is listed and shows beta', () => phone.$('[data-dir="beta"]'), 10000);
    expect(crumbLabels()).toEqual(['~', 'alpha']);

    // Remove the folder after listing but before tapping, reproducing a stale listing
    // after another actor deletes a directory.
    rmSync(path.join(workDir, 'alpha', 'beta'), { recursive: true });

    phone.tap('[data-dir="beta"] .rowhit');
    await phone.until('the server refuses the vanished folder', () => phone.$('[data-browse-error]'), 10000);

    // A real browse refusal omits `root`. Preserve the current folder's breadcrumb trail
    // instead of displaying the refused target or collapsing to a single crumb.
    expect(crumbLabels()).toEqual(['~', 'alpha']);
  });
}, 60000);

runIf('a frame the app cannot read does not take the screen with it', async () => {
  const diagnostic = vi.spyOn(console, 'error').mockImplementation(() => {});
  try {
    await story('bad-frame', async (stack) => {
      const modelId = await stack.startResident('nu');
      const phone = new Phone(stack);
      await phone.open();

      await phone.until('the running session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);
      expect(phone.screen()).toContain('nu');
      // Wait for the launch activity-map burst to settle. Initial output changes
      // `last_activity` and publishes valid maps that clear the frame-error flag.
      // Injecting during that burst let a valid map clear the error before coalesced
      // rendering, reproducing two failures under parallel load.
      await phone.activityMapSettled();

      // Inject the malformed `models` value directly: the current server's types cannot
      // emit it, but version skew can produce incompatible shapes. Nullish fallback alone
      // does not reject a non-array value.
      //
      // Use the channel's next sequence. Gap tracking runs before content validation, so
      // an arbitrary sequence jump would create a missing range for frames that were
      // never sent.
      phone.deliverRawFrame({
        op: 'frame',
        frame: {
          v: 1, channel: 'control', seq: phone.nextSeq('control'), ts: Date.now(),
          type: 'models', content_type: 'application/json', body: { models: 'not an array' },
        },
      });

      // Wait for the error banner, since `render-schedule.ts` coalesces the redraw onto
      // an animation frame. A fixed 200 ms interval passed alone but failed in parallel
      // walkthrough runs. The condition still times out if the banner never renders.
      await phone.until('the screen redraws from the frame it could not read',
        () => phone.$('[data-frame-error]'), 10000);

      // Rejecting the malformed map must preserve the previous readable session list.
      expect(phone.$(`[data-model="${modelId}"]`)).not.toBeNull();
      expect(phone.screen()).toContain('nu');
      // Show skipped-frame feedback on screen because an installed PWA does not expose
      // console errors to the operator.
      expect(phone.$('[data-frame-error]')).not.toBeNull();

      // Inject a valid map through the same connection to verify successful parsing
      // clears the banner. A real publication cannot be expected while nothing changes,
      // since activity maps publish only on change. Do not rely on timeout or dismissal
      // to clear it.
      phone.deliverRawFrame({
        op: 'frame',
        frame: {
          v: 1, channel: 'control', seq: phone.nextSeq('control'), ts: Date.now(),
          type: 'models', content_type: 'application/json',
          body: { models: [{ id: modelId, state: 'running', last_activity: Date.now() }] },
        },
      });
      await phone.until('the valid map has retired the banner', () => !phone.$('[data-frame-error]'));

      expect(phone.$('[data-frame-error]')).toBeNull();
      expect(phone.$(`[data-model="${modelId}"]`)).not.toBeNull();
    });
    expect(diagnostic.mock.calls).toEqual([['the session list could not be read: models must be an array']]);
  } finally {
    diagnostic.mockRestore();
  }
}, 60000);

// After handoff, terminal and phone actions depend on server detection of transcript use.
// Drive the actual handoff command and verify permitted pick-up/removal and refusal while
// a terminal still holds the session.

runIf('a session handed to a terminal can be picked up again from the phone', async () => {
  await story('handed-off-pick-up', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await launchFromTheApp(phone, 'zeta');

    // Leave the phone on the conversation during desk handoff to verify its controls
    // update without navigation.
    stack.handoffResident(modelId);
    await phone.until(
      'the screen says the session went to a terminal',
      () => phone.$('[data-state="handed-off"]'),
      20000,
    );
    // Offer only pick-up after handoff. Keeping Stop would imply the resident still runs
    // while another terminal may hold the transcript.
    await phone.until('the handed-off session offers to be picked up', () => phone.$('[data-pick-up]'));
    expect(phone.$('[data-stop]')).toBeNull();
    expect(stack.registryState(modelId)).toBe('handed-off');

    const resumed = latchStatus(phone, 'data-resume-result');
    phone.tap('[data-pick-up]');
    await phone.until(
      'the session is a live chat again',
      () => phone.$('[data-session][data-mode="running"]') && phone.$('[data-stop]'),
      30000,
    );
    resumed.stop();

    // Require the signed resume acknowledgement and registry state independently of the
    // view's running mode, which a stale activity map could produce.
    expect(resumed.seen).toContain('resumed');
    await phone.until(
      'the server registry confirms the picked-up resident is Running',
      () => stack.registryState(modelId) === 'running',
      30000,
    );
    expect(stack.registryState(modelId)).toBe('running');

    // Require a reply too: a running registry row alone does not establish that a harness
    // relaunched successfully.
    phone.typeInto('[data-chat]', 'are you back');
    phone.slide('[data-send]');
    await phone.until('the picked-up resident answers', () => phone.screen().includes('echo: are you back'), 20000);
  });
}, 120000);

runIf('a session handed to a terminal can be removed, and its folder is not', async () => {
  await story('handed-off-remove', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await launchFromTheApp(phone, 'eta');

    stack.handoffResident(modelId);
    await phone.until(
      'the conversation says the session went to a terminal',
      () => phone.$('[data-state="handed-off"]'),
      20000,
    );

    // A handed-off independent leaf can use single-forget confirmation. The server still
    // determines whether a terminal holds its transcript.
    await phone.until('the handed-off direct session gets its header Remove action',
      () => phone.$('[data-session-remove]'), 10000);
    const remove = phone.$('[data-session-remove]') as HTMLButtonElement;
    expect(remove.disabled).toBe(false);
    expect(remove.getAttribute('aria-label')).toBe('Remove eta');

    phone.tap('[data-session-remove]');
    await phone.until('the confirmation is up', () => phone.$('[data-confirm-forget]'));
    expect(phone.$('[data-confirm-forget]')?.textContent).toContain('files are untouched');

    // Observe `forgotten` before waiting for registry absence. The control plane commits
    // removal before publishing its acknowledgement, so an absent record does not
    // establish that the app received or rendered the result.
    const forgotten = latchStatus(phone, 'data-forget-result');
    phone.tap('[data-confirm-yes]');
    await phone.until(
      'the signed forget result is rendered by the phone',
      () => forgotten.seen.includes('forgotten'),
      25000,
    );
    await phone.until(
      'the session is gone from the authoritative registry',
      () => stack.registryState(modelId) === 'absent',
      25000,
    );
    forgotten.stop();

    // Verify the signed result and registry removal independently of the view.
    expect(forgotten.seen).toContain('forgotten');
    expect(stack.registryState(modelId)).toBe('absent');
    expect(existsSync(path.join(stack.dir, 'work', 'eta'))).toBe(true);
  });
}, 120000);

runIf('a session a terminal still holds refuses to be picked up, and says why', async () => {
  await story('handed-off-in-use', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await launchFromTheApp(phone, 'theta');

    const sessionId = stack.handoffResident(modelId);
    await phone.until(
      'the screen says the session went to a terminal',
      () => phone.$('[data-state="handed-off"]'),
      20000,
    );
    await phone.until('the handed-off session offers to be picked up', () => phone.$('[data-pick-up]'));

    // Launch the same harness with the session id as a complete `--resume` argument,
    // matching the process-table scan used to detect a terminal holder.
    const terminal = spawn(FAKE_HARNESS, ['--resume', sessionId, '--hold-open'], { stdio: 'ignore' });
    try {
      phone.tap('[data-pick-up]');
      await phone.until(
        'the server says a terminal still has it',
        () => phone.$('[data-resume-result="in-use"]'),
        20000,
      );
      // Keep the handed-off state while explaining that the operator must close the
      // terminal.
      expect(phone.screen()).toContain('Close it');
      expect(phone.$('[data-state="handed-off"]')).not.toBeNull();
      // Refuse before relaunching. Starting another harness would create a second writer
      // to the terminal's transcript.
      expect(stack.registryState(modelId)).toBe('handed-off');
      // Keep pick-up available so the operator can retry after closing the terminal
      // without navigating away.
      expect(phone.$('[data-pick-up]')).not.toBeNull();
    } finally {
      terminal.kill('SIGKILL');
    }
  });
}, 120000);

// The silent `--hold-open` fixture cannot produce terminal conversation text. During real
// direct `claude --resume` use, no records pass back through the control plane either.
// This story checks the narrower guarantee: lifecycle markers disclose the unrecorded
// interval when it ends.
runIf('a handed-off conversation is not silently missing', async () => {
  await story('handoff-trace', async (stack) => {
    const modelId = await stack.startResident('handy');
    const phone = new Phone(stack);
    await phone.open();
    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);

    stack.handoffResident(modelId);
    await phone.until(
      'the row says the session went to a terminal',
      () => phone.$(`[data-model="${modelId}"] [data-state="handed-off"]`),
      20000,
    );

    phone.openResident(modelId);
    await phone.until('the handed-off session offers to be picked up', () => phone.$('[data-pick-up]'));

    const resumed = latchStatus(phone, 'data-resume-result');
    phone.tap('[data-pick-up]');
    await phone.until(
      'the session is a live chat again',
      () => phone.$('[data-session][data-mode="running"]') && phone.$('[data-stop]'),
      30000,
    );
    resumed.stop();
    expect(resumed.seen).toContain('resumed');

    // Reopen to verify stored handoff markers rather than relying on a screen that
    // observed the transitions live.
    phone.tap('[data-back]');
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));

    // Require both `handed_off` and `picked_up` markers. Checking only the opening marker
    // previously missed a closing marker dropped by a sequence collision. The two-process
    // sequence case is covered in `crates/tunel-cp/tests/alerts.rs`; this reopen checks
    // stored replay.
    //
    // Check subtypes as marker identities and visible sentences separately. Wording alone
    // can change without altering identity and cannot detect swapped subtypes reliably.
    const opened = phone.$('[data-lifecycle="handed_off"]');
    const closed = phone.$('[data-lifecycle="picked_up"]');
    expect(opened).not.toBeNull();
    expect(closed).not.toBeNull();
    // Explain that terminal conversation is unrecorded during the interval. A handoff
    // label alone does not disclose the missing content.
    expect(opened!.textContent).toContain('Handed off to a terminal');
    expect(opened!.textContent).toContain(
      'Anything said there is not recorded here until it is picked back up.',
    );
    expect(closed!.textContent).toContain('Picked back up from the terminal');
  });
}, 90000);

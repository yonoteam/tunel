// @vitest-environment jsdom
//
// These stories verify the app's visible stop state through the real stack. They cannot
// force a message buffered on the shim connection to be read after a stop:
// `fixtures/fake-harness.sh` emits `init` at turn start but provides no barrier to hold it
// until after a stop.
//
// Rust tests control that ordering. The suite `crates/tunel-cp/tests/stale_connection.rs`
// writes to a shim connection after stopping its resident. The test
// `a_stop_from_another_process_is_not_undone_by_the_daemons_own_connection` in
// `crates/tunel-cp/tests/stop.rs` uses a separate `tunel-cp stop` process. The test
// `a_fresh_connection_speaking_during_a_handoff_leaves_the_handoff_standing` in
// `crates/tunel-cp/tests/daemon.rs` checks handoff ordering. Each was observed failing
// before its fix.
//
// The walkthrough adds verification that a phone-issued stop remains visible on the list
// and session screen. Separate files let vitest run stories in parallel.
import { test, expect } from 'vitest';
import { binariesBuilt } from './server.js';
import { story } from './story.js';
import { testWindow } from '../helpers/test-window.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';
// Read the approved reason from the shared table and check it reaches the screen.
import { REFUSAL_SENTENCE } from '../../src/model/refusals.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));

async function openSession(phone: Phone, modelId: string): Promise<void> {
  await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);
  phone.openResident(modelId);
  await phone.until('the session screen is open', () => phone.$('[data-chat]'));
}

function say(phone: Phone, text: string): void {
  phone.typeInto('[data-chat]', text);
  phone.slide('[data-send]');
}

runIf('a session stopped mid-turn stays stopped on the list', async () => {
  await story('stop-stays-stopped', async (stack) => {
    const modelId = await stack.startResident('lambda');
    const phone = new Phone(stack);
    await phone.open();
    await openSession(phone, modelId);

    await phone.untilTakesMessages(modelId);
    // Send before stopping to exercise the turn/stop ordering, without claiming this
    // forces a buffered post-kill message.
    say(phone, 'work on something');
    await phone.until('the turn is under way', () => phone.screen().includes('work on something'), 20000);

    phone.slide('[data-stop]');
    await phone.until('the server confirms the stop',
      () => phone.$('[data-stop-result="stopped"]'), 30000);

    phone.tap('[data-back]');
    await phone.until("the stopped session's row says so",
      () => phone.$(`[data-model="${modelId}"] [data-state="stopped"]`), 20000);

    // Observe three seconds for an unintended return to `running`, allowing more time
    // than the buffered-message arrival observed in the reproduced failure: the row
    // changed state within one tick of the kill.
    for (let i = 0; i < 6; i += 1) {
      await testWindow(500, 'the row may not flip back in this');
      expect(
        phone.$(`[data-model="${modelId}"] [data-state="stopped"]`),
        'a row that said stopped stopped saying it',
      ).not.toBeNull();
      expect(
        phone.$(`[data-model="${modelId}"] [data-state="running"]`),
        'a stopped session came back as running without anyone starting it',
      ).toBeNull();
    }

    // Check the session screen too: correcting the list alone could leave a Stop slider
    // on a stopped conversation.
    await openSession(phone, modelId);
    expect(phone.$('[data-session][data-mode="running"]')).toBeNull();
    expect(phone.$('[data-stop]')).toBeNull();
  });
}, 120000);

/** Read the session-header pill separately from the list-row pill to detect disagreement
 * between their stopping states. */
function headerPill(phone: Phone): HTMLElement | null {
  return phone.$('.state-slot .statepill');
}

// Mutation: never start the timer in app.ts. The green line stays and the wait expires.
runIf('a stop\'s green line goes on its own', async () => {
  await story('stop-green-line-goes', async (stack) => {
    const modelId = await stack.startResident('lambda');
    const phone = new Phone(stack);
    phone.stopVisibleMs = 300;
    await phone.open();
    await openSession(phone, modelId);
    await phone.untilTakesMessages(modelId);

    phone.slide('[data-stop]');
    await phone.until('the server confirms the stop',
      () => phone.$('[data-stop-result="stopped"]'), 30000);
    await phone.until('the green line has gone on its own',
      () => phone.$('[data-stop-result]') === null, 30000);
  });
}, 120000);

runIf('the header says Stopping… for as long as the row does', async () => {
  await story('stopping-in-the-header', async (stack) => {
    const modelId = await stack.startResident('nu');
    const phone = new Phone(stack);
    await phone.open();
    await openSession(phone, modelId);

    // A running header has no state pill because Stop already indicates liveness. Check
    // that baseline so the later pill must result from the stop gesture.
    await phone.until('the session is live', () => phone.$('[data-stop]'), 20000);
    expect(
      headerPill(phone),
      'the header already carried a pill before anything was stopped, so what appears below proves nothing',
    ).toBeNull();

    // Observe insertions: polling even every 5 ms can miss the short interval between
    // kill and acknowledgement under load. The inserted pill already has `data-state`, so
    // the mutation record captures `stopping` even if the acknowledgement removes it
    // before inspection.
    const seen: string[] = [];
    const slot = phone.$('.state-slot');
    if (!slot) throw new Error('the session header has no state slot');
    const collectInsertedStates = (records: MutationRecord[]) => {
      for (const record of records) {
        for (const node of record.addedNodes) {
          if (node.nodeType !== Node.ELEMENT_NODE) continue;
          const state = (node as HTMLElement).getAttribute('data-state');
          if (state) seen.push(state);
        }
      }
    };
    const observer = new MutationObserver(collectInsertedStates);
    observer.observe(slot, { childList: true });
    phone.slide('[data-stop]');
    try {
      await phone.until('the server confirms the stop', () => phone.$('[data-stop-result="stopped"]'), 30000);
      collectInsertedStates(observer.takeRecords());
    } finally {
      observer.disconnect();
    }
    expect(
      seen,
      'the header never said Stopping… between the pull and the ack, while the row beside it did',
    ).toContain('stopping');

    // The stopping flag clears when kill returns, then reaches the phone in the next
    // activity map. Wait for that publication rather than assuming the acknowledgement
    // already removed the pill.
    await phone.until(
      'the header stops saying Stopping… once the resident is down',
      () => headerPill(phone)?.getAttribute('data-state') !== 'stopping',
      10000,
    );
    phone.tap('[data-back]');
    await phone.until("the stopped session's row says so",
      () => phone.$(`[data-model="${modelId}"] [data-state="stopped"]`), 20000);
  });
}, 120000);

runIf('a stop signed too long ago is refused in words the operator can act on', async () => {
  await story('stop-signed-too-long-ago', async (stack) => {
    const modelId = await stack.startResident('xi');
    const phone = new Phone(stack);
    await phone.open();
    await openSession(phone, modelId);
    await phone.until('the session is live', () => phone.$('[data-stop]'), 20000);

    // Sign a real stop with only the clock substituted synchronously. A zero `issued_at`,
    // including one from a build predating the field, is refused as `stale` by both
    // daemons. The slider normally signs with the current time, so use `asThisDevice` to
    // reach this refusal over a real enrolled session. The synchronous substitution
    // cannot affect other event-loop work.
    const realNow = Date.now;
    try {
      Date.now = () => 0;
      phone.asThisDevice((conn) => conn.sendStop(modelId));
    } finally {
      Date.now = realNow;
    }

    // Check visible text in the target conversation. An attribute alone could exist
    // without a readable explanation.
    // The bubble's title names the command; its preview is the reason.
    await phone.until(
      'the conversation says the stop was signed too long ago',
      () => phone.all('[data-lifecycle="refused"] [data-record-preview]')
        .some((p) => p.textContent === REFUSAL_SENTENCE.stale),
      20000,
    );
    // Include the command name with its reason so the operator can identify which action
    // was refused.
    expect(REFUSAL_SENTENCE.stale).toBe('It was signed too long ago. Send it again.');
    expect(phone.screen()).toContain('Stop refused');

    // A refusal must leave the resident running and Stop available, rather than reporting
    // refusal after executing the stop.
    expect(
      phone.$('[data-stop]'),
      'the session stopped anyway, so what was drawn was a report on a command that ran',
    ).not.toBeNull();
    await testWindow(1000, 'a refused stop may not go on to stop the session in this');
    expect(phone.$('[data-stop]')).not.toBeNull();
  });
}, 120000);

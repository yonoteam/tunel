// @vitest-environment jsdom
//
// A stop that stays stopped, driven end to end.
//
// ## This file is a regression check, and it is not the instrument
//
// The defect it guards against is a race the walkthrough cannot reproduce.
// `fixtures/fake-harness.sh` sleeps a second and then emits, so a stop landing
// mid-turn kills it before its next `init` line exists: there is no buffered
// message left on the socket for the control plane to read after the kill, and
// therefore nothing here can make a stop come undone. The mutation rule — "a
// test that has never failed has not been shown to check anything" — is
// answered somewhere else for this behaviour.
//
// The instrument is in Rust: `crates/tunel-cp/tests/stale_connection.rs` drives
// a shim connection by hand, stops the resident, and writes on the connection
// the stop killed; `crates/tunel-cp/tests/stop.rs`'s
// `a_stop_from_another_process_is_not_undone_by_the_daemons_own_connection`
// does the same with the stop typed as a real `tunel-cp stop` in a process of
// its own; and `tests/daemon.rs`'s
// `a_fresh_connection_speaking_during_a_handoff_leaves_the_handoff_standing`
// covers the handoff half. Every one of those was watched failing before it
// passed.
//
// What this file adds is the layer none of them reach: a real stop, from a real
// phone, through a real stack, watched on the screen the operator is actually
// looking at. A row that says `stopped` and then goes back to saying something
// else is the complaint in the operator's own words, and this is the only place
// that sentence can be checked as a sentence.
//
// Its own file rather than more of `stories.test.ts`, because vitest runs
// files in parallel.
import { test, expect } from 'vitest';
import { binariesBuilt } from './server.js';
import { story } from './story.js';
import { testWindow } from '../helpers/test-window.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';
// The sentence the operator reads, taken from the app rather than retyped
// here. Two tables carry it — this one and `REFUSAL_REASON` in `trace.ts`,
// which is what actually draws the row — so asserting the app's own string
// checks that the sentence reaches the screen *and* that the two agree.
import { refusalReason } from '../../src/model/refusals.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));

/** Opens a session from the list, the way a thumb does. */
async function openSession(phone: Phone, modelId: string): Promise<void> {
  await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);
  phone.openResident(modelId);
  await phone.until('the session screen is open', () => phone.$('[data-chat]'));
}

/** Sends a message from the composer, the way a thumb does. */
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
    // A turn in flight is the state the defect needed: the stop lands while
    // the harness is mid-answer, so what it says next was composed before it
    // was killed.
    say(phone, 'work on something');
    await phone.until('the turn is under way', () => phone.screen().includes('work on something'), 20000);

    phone.slide('[data-stop]');
    await phone.until('the server confirms the stop',
      () => phone.$('[data-stop-result="stopped"]'), 30000);

    phone.tap('[data-back]');
    await phone.until("the stopped session's row says so",
      () => phone.$(`[data-model="${modelId}"] [data-state="stopped"]`), 20000);

    // And it goes on saying so. Three seconds is many heartbeats and far more
    // than the window a buffered message would arrive in — under the defect
    // the row flipped back within one tick of the kill.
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

    // The session screen agrees with the list. A row corrected on the list
    // while the session behind it still offered a stop slider would be the
    // same lie, one screen along.
    await openSession(phone, modelId);
    expect(phone.$('[data-session][data-mode="running"]')).toBeNull();
    expect(phone.$('[data-stop]')).toBeNull();
  });
}, 120000);

/** The pill in the *session header* — not the one on the list row, which has
 *  drawn `Stopping…` since the flag existed. The disagreement between the two
 *  is the whole subject of the story below. */
function headerPill(phone: Phone): HTMLElement | null {
  return phone.$('.state-slot .statepill');
}

runIf('the header says Stopping… for as long as the row does', async () => {
  await story('stopping-in-the-header', async (stack) => {
    const modelId = await stack.startResident('nu');
    const phone = new Phone(stack);
    await phone.open();
    await openSession(phone, modelId);

    // A running session's header is deliberately silent — the slider below it
    // already says the resident is live. That silence is what the pull has to
    // break, so it is asserted before the pull rather than assumed.
    await phone.until('the session is live', () => phone.$('[data-stop]'), 20000);
    expect(
      headerPill(phone),
      'the header already carried a pill before anything was stopped, so what appears below proves nothing',
    ).toBeNull();

    // Observe insertions rather than polling. The mark lives exactly as long
    // as the kill, which against the fake harness is a fraction of a second;
    // even polling every 5 ms can miss an insertion and removal between two
    // samples on a loaded machine. The state pill is inserted as one node with
    // its data-state already set, so the mutation record preserves the
    // transition even if the ack removes it before the next sample.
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

    // And it stops saying it. Not immediately at the ack: the flag is cleared
    // when the kill returns and reaches the phone on the next activity map,
    // which is a heartbeat away — a bounded wait, not a race, because nothing
    // clears it later.
    await phone.until(
      'the header stops saying Stopping… once the resident is down',
      () => headerPill(phone)?.getAttribute('data-state') !== 'stopping',
      10000,
    );
    // The list agrees, which is the sentence the complaint was made in.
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

    // The app's own stop, composed by the app's own code, with one thing
    // stood in for: the clock. `issued_at: 0` is what a build that predates
    // the field stamps, and both daemons refuse that as `stale` — which is
    // what makes this the one refusal word reachable end to end from a real
    // enrolment. The window is synchronous, so nothing else in the app can
    // read the substituted clock.
    //
    // Reached through `asThisDevice` because the screen cannot compose it: a
    // slider always signs the moment it is pulled. Nothing here doctors the
    // app, and the frame that arrives is a real one from a real enrolment.
    const realNow = Date.now;
    try {
      Date.now = () => 0;
      phone.asThisDevice((conn) => conn.sendStop(modelId));
    } finally {
      Date.now = realNow;
    }

    // The sentence, on the screen, in the conversation the command was aimed
    // at — not a `data-` attribute, which a row can carry while rendering
    // nothing a person can read.
    const sentence = refusalReason('stale')!;
    await phone.until(
      'the conversation says the stop was signed too long ago',
      () => phone.screen().includes(sentence),
      20000,
    );
    // With the command it is about in front of it. The reason alone would not
    // say *what* was refused, and the two are composed as one line.
    expect(phone.screen()).toContain(`Stop — ${sentence}`);

    // And it was a refusal, not a slow stop: the resident is untouched and
    // the slider is still there to pull.
    expect(
      phone.$('[data-stop]'),
      'the session stopped anyway, so what was drawn was a report on a command that ran',
    ).not.toBeNull();
    await testWindow(1000, 'a refused stop may not go on to stop the session in this');
    expect(phone.$('[data-stop]')).not.toBeNull();
  });
}, 120000);

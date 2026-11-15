// @vitest-environment jsdom
//
// A Codex resident, driven end to end.
//
// Every other layer that touched this feature could be green with it entirely
// broken. The Rust units call the adapter with a hand-made server request; the
// view units call a card renderer with a hand-made item; the device stories
// measure the launch controls' geometry and never wait for a resident to answer.
// None of them run `codex app-server`, and the whole point of the round is that
// picking Codex on the sheet produces a resident that talks — through a real
// `tunneld`, a real `tunel-cp`, a real shim speaking JSON-RPC, and a stand-in
// server that reproduces the awkward parts of the real one
// (`fixtures/fake-codex.mjs`).
//
// Its own file rather than more of `stories.test.ts`, because vitest runs
// files in parallel.
import { spawn, type ChildProcess } from 'node:child_process';
import { existsSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { test, expect } from 'vitest';
import { binariesBuilt, FAKE_CODEX, type Stack } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));

/* ---------------------------------------------------------------------------
 * Starting one.
 * ------------------------------------------------------------------------- */

/** Starts a Codex resident the way the operator has to: the folder picker, a
 *  name, Codex selection, and then Create & launch.
 *
 *  There is no shortcut to stand in for this. `tunel-cp start` does now take a
 *  `--harness` argument, but `Stack.startResident` does not pass one, so the
 *  residents it starts are always the default harness — a phone story still
 *  has to select Codex in the launch composition. A story
 *  that reached for the flag instead would be testing the desk's path while
 *  claiming to test the phone's.
 *
 *  Returns the model id the launch landed on, read off the session screen. */
async function launchCodex(phone: Phone, folder: string): Promise<string> {
  phone.tap('[data-new-resident]');
  await phone.until('the folder picker is listing', () => phone.$('[data-launch-here]'), 10000);
  phone.typeInto('[data-resident-name]', folder);
  phone.typeInto('[data-new-dir]', folder);
  phone.tap('[data-harness="codex"]');
  phone.tap('[data-create-launch]');
  await phone.until('the new session opens', () => phone.$('[data-chat]'), 30000);
  const modelId = phone.$('[data-session]')?.getAttribute('data-session');
  if (!modelId) throw new Error(`the launched session's screen carries no model id; it reads: ${phone.screen().slice(0, 400)}`);
  await settleLaunch(phone, modelId);
  return modelId;
}

/** The end of a launch from the phone.
 *
 *  `[data-chat]` says the screen navigated, not that anything is behind it.
 *  For a Codex resident there is a great deal behind it — a spawned
 *  `app-server`, a handshake, a `thread/start`, and a turn — and every one of
 *  those is a place this could stop with a screen that looks perfectly
 *  healthy. So the launch is not finished until the resident has answered
 *  something. The control plane acks a launch when the unit starts, before the
 *  shim has dialled back in, and a chat that arrives in that window is refused
 *  outright, by design and with no queue behind it — so the message goes once
 *  the resident reads running, never before. */
async function settleLaunch(phone: Phone, modelId: string): Promise<void> {
  await phone.untilTakesMessages(modelId);
  say(phone, 'still there');
  await phone.until('the resident answers on the newly opened session',
    () => phone.screen().includes('echo: still there'), 20000);
}

async function launchCodexAt(phone: Phone, name: string, folder: string): Promise<string> {
  phone.tap('[data-new-resident]');
  await phone.until('the folder picker is listing', () => phone.$('[data-launch-here]'), 10000);
  const existing = phone.$(`[data-dir="${folder}"]`);
  if (existing) {
    phone.tap(`[data-dir="${folder}"] .rowhit`);
    await phone.until('the shared-directory warning appears', () => phone.$('[data-occupied-warning]'), 10000);
    phone.typeInto('[data-resident-name]', name);
    phone.tap('[data-harness="codex"]');
  } else {
    phone.typeInto('[data-resident-name]', name);
    phone.typeInto('[data-new-dir]', folder);
    phone.tap('[data-harness="codex"]');
  }
  phone.tap(existing ? '[data-launch-here]' : '[data-create-launch]');
  await phone.until('the new session opens', () => phone.$('[data-chat]'), 30000);
  const modelId = phone.$('[data-session]')?.getAttribute('data-session');
  if (!modelId) throw new Error(`the launched session's screen carries no model id; it reads: ${phone.screen().slice(0, 400)}`);
  await settleLaunch(phone, modelId);
  return modelId;
}

/** Sends a message from the composer, the way a thumb does. */
function say(phone: Phone, text: string): void {
  phone.typeInto('[data-chat]', text);
  phone.slide('[data-send]');
}

/* ---------------------------------------------------------------------------
 * The stories.
 * ------------------------------------------------------------------------- */

// The tap the whole round exists for. What makes this more than a launch story
// is the second half: the row in the list says which harness it is, and the
// resident answers in a Codex thread item that had to survive the app-server
// wire, the shim's projection, the store, the link, and a renderer that reads a
// Codex record only because the activity map told it what this resident is.
runIf('a session launched as Codex says so on the map, and answers', async () => {
  await story('codex-launch', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await launchCodex(phone, 'codex-alpha');

    // Its own words, in answer to something typed after the launch settled.
    say(phone, 'hello there');
    await phone.until('the resident answers what was typed',
      () => phone.screen().includes('echo: hello there'), 20000);

    // And the map says what it is running, which is the one thing an operator
    // with two sessions open cannot otherwise tell without opening both. Read
    // off the row itself, not the screen as a whole: `Codex` appearing
    // somewhere on a page that also carries a launch chooser would say nothing.
    phone.tap('[data-back]');
    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 15000);
    const badge = phone.$(`[data-model="${modelId}"] [data-harness]`);
    expect(badge?.textContent).toContain('Codex');
  });
}, 120000);

runIf('same-directory Codex residents keep distinct threads and resume only their own history', async () => {
  await story('codex-same-directory', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const firstId = await launchCodexAt(phone, 'codex-first', 'shared');
    say(phone, 'first resident history marker');
    await phone.until('the first resident records its marker',
      () => phone.screen().includes('echo: first resident history marker'), 15000);

    phone.tap('[data-back]');
    await phone.until('the workspace list returns', () => phone.$('[data-workspaces-shell]'), 10000);
    const secondId = await launchCodexAt(phone, 'codex-second', 'shared');
    say(phone, 'second resident history marker');
    await phone.until('the second resident records its marker',
      () => phone.screen().includes('echo: second resident history marker'), 15000);

    const registry = JSON.parse(readFileSync(path.join(stack.dir, 'residents.json'), 'utf8')) as
      Record<string, { dir: string; session_id?: string | null; state?: string }>;
    expect(registry[firstId]?.dir).toBe(registry[secondId]?.dir);
    expect(registry[firstId]?.session_id).not.toBe(registry[secondId]?.session_id);

    const sharedDir = path.join(stack.dir, 'work', 'shared');
    const historyFiles = readdirSync(sharedDir).filter((name) => name.startsWith('.codex-fake-history'));
    expect(historyFiles).toHaveLength(2);
    const firstHistoryFile = historyFiles.find((file) => file.includes(firstId));
    const secondHistoryFile = historyFiles.find((file) => file.includes(secondId));
    expect(firstHistoryFile).toBeTruthy();
    expect(secondHistoryFile).toBeTruthy();
    const firstHistory = readFileSync(path.join(sharedDir, firstHistoryFile!), 'utf8');
    const secondHistory = readFileSync(path.join(sharedDir, secondHistoryFile!), 'utf8');
    expect(firstHistory).toContain('first resident history marker');
    expect(firstHistory).not.toContain('second resident history marker');
    expect(secondHistory).toContain('second resident history marker');
    expect(secondHistory).not.toContain('first resident history marker');

    phone.tap('[data-back]');
    await phone.until('the workspace list returns after the second session', () => phone.$('[data-workspaces-shell]'), 10000);
    phone.openResident(firstId);
    await phone.until('the first Codex session returns', () => phone.$(`[data-session="${firstId}"]`), 10000);
    phone.slide('[data-stop]');
    await phone.until('the first Codex resident is stopped',
      () => phone.$('[data-stop-result="stopped"]'), 30000);
    await phone.until('the first Codex session can be picked up', () => phone.$('[data-pick-up]'), 10000);
    phone.tap('[data-pick-up]');
    await phone.until('the first Codex thread resumes and registers with its own history', () => {
      const currentRegistry = JSON.parse(readFileSync(path.join(stack.dir, 'residents.json'), 'utf8')) as
        Record<string, { state?: string; session_id?: string | null }>;
      const resumed = stack.codexJournal().find((entry) =>
        entry.method === 'thread/resume' && entry.residentKey === firstId);
      return currentRegistry[firstId]?.state === 'running'
        && resumed?.threadId === registry[firstId]?.session_id
        && Number(resumed?.historyTurnCount) > 0
        && phone.$(`[data-session="${firstId}"][data-mode="running"]`)
        && phone.$('[data-stop]');
    }, 30000);
    await phone.until('the first trace does not import the other resident marker',
      () => !phone.screen().includes('second resident history marker'), 10000);
    const journal = stack.codexJournal();
    const firstStart = journal.find((entry) => entry.method === 'thread/start' && entry.residentKey === firstId);
    const secondStart = journal.find((entry) => entry.method === 'thread/start' && entry.residentKey === secondId);
    const firstResume = journal.find((entry) => entry.method === 'thread/resume' && entry.residentKey === firstId);
    expect(firstStart?.threadId).toBe(registry[firstId]?.session_id);
    expect(secondStart?.threadId).toBe(registry[secondId]?.session_id);
    expect(firstStart?.threadId).not.toBe(secondStart?.threadId);
    expect(firstResume?.threadId).toBe(firstStart?.threadId);
    expect(firstResume?.historyTurnCount).toBeGreaterThan(0);
  });
}, 180000);

// A Codex approval is not the Claude one with a different word in it. It
// arrives as a JSON-RPC server→client *request* — the turn is blocked on a
// reply to an id, not on a line of stdin — and the decision goes back as
// `accept` or `decline` in a shape chosen per method. Every one of those steps
// is invisible from the phone, so the only thing worth asserting is what the
// operator sees and what the harness was handed.
runIf('a Codex resident blocked on a command asks the phone, and a tap lets it go', async () => {
  await story('codex-approval', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await launchCodex(phone, 'codex-beta');

    say(phone, 'ask-permission');
    await phone.until('the card reaches the phone', () => phone.$('[data-approval]'), 25000);
    const requestId = phone.$('[data-approval]')!.getAttribute('data-approval')!;

    // What is being asked, on the card itself. The command is also traced
    // beside the card as the work that started, so reading the screen as a
    // whole would pass for a card that named a tool and hid the command —
    // which is asking someone to grant authority over something they cannot
    // read.
    expect(phone.$(`[data-approval="${requestId}"]`)?.textContent).toContain('rm -rf build');

    // The turn is *held*, which is the whole reason the broker exists and the
    // one thing a card on a screen does not say by itself. The fixture answers
    // every message it is given; this one it has not, because it cannot go on
    // until a decision comes back to that request's id.
    expect(phone.screen()).not.toContain('decision-was-');

    phone.tap('[data-approve]');

    // The harness's own account of what it was handed — not the phone's
    // picture of what it sent. `accept` is the word this protocol's command
    // approval takes; an allow that reached the server as anything else would
    // look identical everywhere on this screen.
    await phone.until('the resident was let go',
      () => phone.screen().includes('decision-was-accept'), 25000);
    // And the command ran: the item the approval was gating finishes, which is
    // what "let go" means for a Codex turn.
    await phone.until('the command the question was about completed',
      () => phone.screen().includes('command: rm -rf build — completed, exit 0'), 25000);

    // The trace carries the outcome, and the card stops offering a decision.
    await phone.until('the outcome is in the trace',
      () => phone.$(`[data-approval-resolved="${requestId}"]`), 25000);
    expect(phone.$(`[data-approval-resolved="${requestId}"]`)?.getAttribute('data-approval-outcome'))
      .toBe('allowed');
    expect(phone.$('[data-approve]')).toBeNull();
  });
}, 120000);

// Codex takes questions back. `serverRequest/resolved` arrives when a turn ends
// or is interrupted, for a request nobody answered — and tunel's pending store
// resolves only on a tap, an expiry sweep, or the resident's death, so without
// the whole fold (a new adapter verb, a new outcome word, and a renderer that
// accepts it) the card sits there fully interactive for fifteen minutes, over a
// request that no longer exists.
//
// The assertion is the *buttons*, deliberately. Every layer of that fold can be
// in place and the last one refuse the outcome word — `parseApprovalResolved`
// hard-rejects an outcome it does not know — and the symptom of that is a card
// that still offers Allow and Deny while a looser check ("some card element is
// gone", "the screen no longer says Approve") passes happily.
runIf('a card the harness withdraws stops asking', async () => {
  await story('codex-withdrawn', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await launchCodex(phone, 'codex-gamma');

    say(phone, 'ask-permission');
    await phone.until('the card reaches the phone', () => phone.$('[data-approval]'), 25000);
    const requestId = phone.$('[data-approval]')!.getAttribute('data-approval')!;
    // The card was answerable before the withdrawal — otherwise the assertions
    // below are about a card that never offered anything.
    expect(phone.$('[data-approve]')).not.toBeNull();
    expect(phone.$('[data-decline]')).not.toBeNull();

    // The harness takes the question back. Nobody answered it and nobody
    // missed it.
    say(phone, 'withdraw-it');

    // Nothing left to press. This is waited on *first*, before the record that
    // ought to have caused it: the whole fold can be in place bar the last
    // step and the symptom is a card that still takes a decision, so the
    // buttons are the quantity that was wrong and the record is the
    // explanation. Both buttons, because a card that kept either of them would
    // send a decision to an id the server has already let go.
    await phone.until('the card stops offering a decision',
      () => phone.$('[data-approve]') === null && phone.$('[data-decline]') === null, 25000);

    expect(phone.$(`[data-approval-resolved="${requestId}"]`)?.getAttribute('data-approval-outcome'))
      .toBe('withdrawn');
    // And it says why, in words that do not accuse the operator of missing
    // something: an expiry means nobody was there, and this was never theirs
    // to answer.
    expect(phone.screen()).toContain('the resident withdrew the question before it was answered');

    // The card's *own* sentence, which is a different string in a different
    // place from the footnote above and was the one telling an untruth: every
    // settled request used to read "This was already answered", including one
    // nobody answered. Read off the card rather than off the screen, because
    // the screen also carries the footnote — an assertion on the page as a
    // whole would pass on the footnote alone and say nothing about the card.
    const closed = phone.$(`[data-approval="${requestId}"] [data-approval-closed]`);
    expect(closed?.textContent).toBe('Withdrawn before anyone answered.');
    // Stated as its own assertion rather than left implicit in the one above:
    // the failure this closes is a card claiming an answer that never
    // happened, and that claim is the thing to name.
    expect(closed?.textContent).not.toContain('already answered');
  });
}, 120000);

// The stop guarantee is not the adapter's: `turn/interrupt` is never on the
// kill path, and a hostile harness cannot weaken it. What this story is about
// is that a Codex resident is stopped by exactly the same path a Claude one is
// — the phone's slider, the launcher's freeze-kill-thaw, and a poll that does
// not ack until the unit is positively gone — and that the server's own
// registry, not just the screen, agrees.
runIf('stopping a Codex resident is confirmed down', async () => {
  await story('codex-stop', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await launchCodex(phone, 'codex-delta');

    phone.slide('[data-stop]');
    await phone.until('the server confirms the stop',
      () => phone.$('[data-stop-result="stopped"]'), 30000);
    // The screen the stop lands on is the one it can be picked up from.
    await phone.until('the session offers to be picked up', () => phone.$('[data-pick-up]'), 15000);
    // The server's own answer, from its registry file. `stopped` is the state
    // that authorizes a resume and an irreversible forget; `unreachable` is
    // what a death nothing could confirm leaves behind, and the two are not
    // interchangeable.
    expect(stack.registryState(modelId)).toBe('stopped');
  });
}, 120000);

/* ---------------------------------------------------------------------------
 * The handshake.
 * ------------------------------------------------------------------------- */

/** Every delta this build asks the server not to send, as the shim's own
 *  `initialize` names them (`crates/tunel-cp/src/bin/harness/codex/session.rs`).
 *
 *  Written out rather than derived, because a list derived from what was sent
 *  would agree with anything that was sent. The two sides are meant to be
 *  compared by eye when either changes. */
const OPTED_OUT = [
  'item/agentMessage/delta',
  'item/reasoning/textDelta',
  'item/reasoning/summaryTextDelta',
  'item/plan/delta',
  'item/commandExecution/outputDelta',
  'item/fileChange/outputDelta',
  'command/exec/outputDelta',
  'process/outputDelta',
  'item/mcpToolCall/progress',
];

// The one claim in this whole integration that no trace can settle, and the
// one whose failure is silent in both directions. Opting out of the delta
// stream produces no record when it works; a param name the server has never
// had is accepted without an error, so the absence of a complaint proves
// nothing either. If the opt-out is wrong the trace store fills with one
// record per token — the shim's spool was sized for harness-sized records —
// and nothing anywhere says why.
//
// So this reads the bytes the client actually sent, out of the journal the
// fixture keeps, and asserts the list is the one the session claims to send.
runIf('the handshake opts out of the delta stream, and keeps the turn markers', async () => {
  await story('codex-handshake', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await launchCodex(phone, 'codex-epsilon');

    // The resident's own `initialize`, told apart by process: choosing the
    // Codex row starts a short-lived Codex for the control plane's model
    // list, which handshakes too, and its `initialize` is earlier on the
    // journal. The resident's process is the one that started the thread.
    const journal = stack.codexJournal();
    const residentPid = journal.find((e) => e.method === 'thread/start')?.pid;
    const initialize = journal.find((e) => e.method === 'initialize' && e.pid === residentPid);
    if (!initialize) {
      throw new Error(`no initialize reached the app-server; the journal reads: ${JSON.stringify(stack.codexJournal()).slice(0, 600)}`);
    }
    const params = initialize.params as { capabilities?: { optOutNotificationMethods?: unknown } };
    const sent = params.capabilities?.optOutNotificationMethods;
    expect(sent).toEqual(OPTED_OUT);

    // The other half of the same decision, and the one a copy-paste widening of
    // that list would break: `turn/started` and `turn/completed` are the only
    // source of the active turn id, and `turn/steer` is refused without it. A
    // build that opted out of those would still have a working first message
    // and no way to say a second one into a running turn.
    expect(sent).not.toContain('turn/started');
    expect(sent).not.toContain('turn/completed');

    // Measured rather than assumed: no delta record reached the trace. The list
    // above is what was *asked for*, and a server free to ignore it is exactly
    // why that is not the same fact.
    say(phone, 'hello there');
    await phone.until('the resident answers', () => phone.screen().includes('echo: hello there'), 20000);
    expect(phone.screen()).not.toContain('delta');
  });
}, 120000);

/* ---------------------------------------------------------------------------
 * The account of what was done at the keyboard.
 * ------------------------------------------------------------------------- */

/** Every row the app has marked as something this tunnel did not witness, as
 *  text.
 *
 *  Read off `data-imported` rather than off the screen as a whole, because the
 *  screen as a whole cannot tell an imported record from a witnessed one — and
 *  the claim the whole round is about is exactly that difference. A build that
 *  drew the keyboard's words as ordinary live records would pass every
 *  screen-text assertion and would be lying to the operator about who said
 *  what, when, and where. */
function importedText(phone: Phone): string {
  return phone.all('[data-imported]').map((row) => row.textContent ?? '').join('\n');
}

/** How many imported rows carry a given phrase. The unit of duplication is a
 *  row: one held item becomes one row, and an item imported twice becomes two.
 *  Counting occurrences in a flat string would also count a phrase that
 *  happened to appear twice inside one row. */
function importedRowsSaying(phone: Phone, phrase: string): number {
  return phone.all('[data-imported]').filter((row) => (row.textContent ?? '').includes(phrase)).length;
}

/** Stops a running session from its own screen and picks it back up, which is
 *  the only route a Codex resume has: a resume is a signed frame from an
 *  enrolled device, and the pick-up button is where the operator signs it. */
async function stopAndPickUp(phone: Phone): Promise<void> {
  phone.slide('[data-stop]');
  await phone.until('the server confirms the stop', () => phone.$('[data-stop-result="stopped"]'), 30000);
  await phone.until('the session offers to be picked up', () => phone.$('[data-pick-up]'), 15000);
  phone.tap('[data-pick-up]');
  await phone.until(
    'the session is a live chat again',
    () => phone.$('[data-session][data-mode="running"]') && phone.$('[data-stop]'),
    30000,
  );
}

// The story the whole round exists for, and the first thing anywhere to run the
// path end to end. Every layer below it is green with the path broken: the
// adapter units hand `Held` to a control plane by hand, the shim units feed a
// resume reply to a session with no daemon behind it, the daemon units publish
// into a store no phone reads, and the app units render an imported item nobody
// imported. What none of them can answer is whether a thread's history, held by
// a process that only exists while a resident runs, reaches the operator's
// transcript at all — through the app-server wire, the shim's forwarding, the
// cursor, the store, the link and the renderer.
//
// The arrangement is the fixture's `at-the-keyboard` trigger: a turn appended
// to the thread's history that this connection emitted no notification for. So
// the words asserted on below have never been on the wire when the resident is
// stopped, and there is no route by which they can reach the trace except a
// resume that read them out of history.
runIf('a Codex session picked back up carries what was said at the keyboard', async () => {
  await story('codex-keyboard-account', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await launchCodex(phone, 'codex-zeta');

    // The thread gains a turn nobody watched. Waited on rather than assumed:
    // the acknowledgement is said only after the history is on disk, so seeing
    // it is what makes the stop below a stop of a thread that has something to
    // say.
    say(phone, 'at-the-keyboard fence-line');
    await phone.until(
      'the thread has gained a turn the tunnel never saw',
      () => phone.screen().includes('arranged-held-turn fence-line'),
      25000,
    );

    await stopAndPickUp(phone);

    // The words themselves, in the rows the app marked as not witnessed here.
    // Both sides of the held turn: an account that carried the model's answer
    // and dropped the prompt it answered would read as the resident talking to
    // itself.
    await phone.until(
      'what was said at the keyboard is in the trace, marked imported',
      () => importedText(phone).includes('at the keyboard I answered: fence-line'),
      30000,
    );
    expect(importedText(phone)).toContain('at the keyboard I said: fence-line');

    // And the bound held: a resume hands back the *whole* thread, including
    // every turn this phone watched live, so an import with no bound would
    // deliver the launch conversation back to the operator as though a
    // terminal had said it. `echo: still there` was witnessed here, live, and
    // must not be among the words this screen attributes to a keyboard.
    expect(importedText(phone)).not.toContain('echo: still there');
  });
}, 180000);

// The cursor's whole job, and the one claim in this round that only a second
// pick-up can settle. The debt is durable and the shim forwards the entire
// thread on every resume, so nothing about the first pick-up says whether the
// second one will say it all again — and a transcript that repeats itself every
// time the operator picks a session up is worse than one that says nothing,
// because the duplicate is indistinguishable from the model having really
// repeated itself.
//
// Nothing is said to the resident between the two pick-ups, and that is
// deliberate rather than economical: a turn run in between would be watched to
// its end, `last_seen_turn_id` would move past the keyboard turn, and *that*
// bound would be what suppressed the second import. The story would then pass
// with the cursor removed entirely — which was measured, by removing it.
runIf('a second pick-up does not carry the keyboard period again', async () => {
  await story('codex-keyboard-once', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await launchCodex(phone, 'codex-eta');

    say(phone, 'at-the-keyboard gate-post');
    await phone.until(
      'the thread has gained a turn the tunnel never saw',
      () => phone.screen().includes('arranged-held-turn gate-post'),
      25000,
    );

    await stopAndPickUp(phone);
    await phone.until(
      'the keyboard period reached the trace once',
      () => importedText(phone).includes('at the keyboard I answered: gate-post'),
      30000,
    );

    await stopAndPickUp(phone);
    // The sync point, and the reason a negative assertion here is bounded
    // rather than hopeful: a Codex pick-up mark is held back until the held
    // period has been dealt with, so a second `resumed` on this screen means
    // the second period has been through the cursor. Waiting for anything else
    // would be asserting that nothing arrived before it had a chance to.
    await phone.until(
      'the second pick-up has been accounted for',
      () => phone.all('[data-lifecycle="resumed"]').length >= 2,
      30000,
    );

    // Read back the way a phone that was elsewhere reads it: closed and
    // reopened, so the account comes from the store rather than from whatever
    // this screen happened to catch as it went by. A duplicate written to the
    // store and never delivered live would otherwise be invisible here.
    phone.tap('[data-back]');
    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 15000);
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'), 15000);
    await phone.until(
      'the replayed account carries the keyboard period',
      () => importedText(phone).includes('at the keyboard I answered: gate-post'),
      25000,
    );

    // Once each, both sides.
    expect(importedRowsSaying(phone, 'at the keyboard I answered: gate-post')).toBe(1);
    expect(importedRowsSaying(phone, 'at the keyboard I said: gate-post')).toBe(1);
  });
}, 240000);

/* ---------------------------------------------------------------------------
 * A question with nothing to tap.
 * ------------------------------------------------------------------------- */

/** The answers this stack's Codex fixture was actually handed for one request,
 *  read out of the journal it appends to — or `null` if it has not been
 *  answered yet.
 *
 *  This, and not the screen, is what "the words reached the harness" means.
 *  Every layer between the field and the app-server can be green with the
 *  answer mangled: the card can hold the sentence, the signed frame can carry
 *  it, the control plane can record it, and the adapter can still cut it at
 *  its commas or file it under the wrong question id on the way out. The
 *  journal is the only place a story can read the bytes that left this side,
 *  keyed by the question's own id — which is the half a screen assertion
 *  cannot see at all, since the phone never learns what the ids were. */
function answerHandedToHarness(stack: Stack, cardId: string): unknown | null {
  // The card's id and the harness's are deliberately not the same string, and
  // a story that compared them directly would be asserting they are.
  //
  // Codex numbers its server requests with a counter that restarts in every
  // process, so a pick-up re-issues an id whose *resolution* is already in the
  // session's trace — and the phone then draws the new card as answered, with
  // nothing on it to answer with. The tunnel therefore stamps every id with
  // the epoch of the process that raised it. That stamp is the tunnel's alone
  // and never goes back on the wire: the harness is answered under the id it
  // minted, which is everything after the stamp, and this journal is keyed by
  // that.
  const wireId = cardId.includes('.') ? cardId.slice(cardId.indexOf('.') + 1) : cardId;
  const line = stack.codexJournal()
    .filter((e) => e.answerTo !== undefined && String(e.answerTo) === wireId)
    .pop();
  if (!line) return null;
  const result = line.result as { answers?: unknown } | null;
  return result?.answers ?? null;
}

/** Every file the control plane's trace store has written for this stack. */
function traceStoreFiles(stack: Stack): string[] {
  const root = path.join(stack.dir, 'traces');
  if (!existsSync(root)) return [];
  const out: string[] = [];
  const walk = (dir: string): void => {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      const full = path.join(dir, entry.name);
      if (entry.isDirectory()) walk(full);
      else out.push(full);
    }
  };
  walk(root);
  return out;
}

/** One stored channel as two readings of the same bytes: the file as it is on
 *  disk, and every record in it rejoined out of its pieces.
 *
 *  The second reading is what keeps a "this string appears nowhere" assertion
 *  from being answered by the record's own framing. A record too large for one
 *  frame is carried as several that share a sequence and split the *serialized
 *  text* between them (`split_record`, `crates/tunel-cp/src/store.rs`), so a
 *  string straddling a cut is in no single piece and a substring search over
 *  the raw bytes finds nothing while the record plainly contains it.
 *
 *  Both readings rather than only the second, because the first is the one
 *  that would catch the store writing something this rejoin does not
 *  understand. `chunk` is the piece body `split_record` produces; anything
 *  else is a whole record and stands for itself. */
function storedText(file: string): string[] {
  const raw = readFileSync(file, 'utf8');
  const bySeq = new Map<number, string[]>();
  for (const line of raw.split('\n')) {
    if (line.trim().length === 0) continue;
    let frame: { seq?: number; part?: number; body?: { chunk?: unknown } };
    try {
      frame = JSON.parse(line) as typeof frame;
    } catch {
      continue; // a half-written trailing line; the raw reading still covers it
    }
    const seq = typeof frame.seq === 'number' ? frame.seq : -1;
    const chunk = typeof frame.body?.chunk === 'string' ? frame.body.chunk : line;
    const pieces = bySeq.get(seq) ?? [];
    pieces[typeof frame.part === 'number' ? frame.part : pieces.length] = chunk;
    bySeq.set(seq, pieces);
  }
  return [raw, ...Array.from(bySeq.values()).map((pieces) => pieces.join(''))];
}

/** The words the app puts in a question's answer field, as a value rather than
 *  as text on the screen: an `<input>`'s contents are not in `textContent`,
 *  and a `password` field's are not readable any other way at all. */
function answerFieldValue(phone: Phone, requestId: string, at = 0): string | null {
  const field = phone.$(`[data-approval="${requestId}"] input[data-answer-text="${at}"]`);
  return field === null ? null : (field as HTMLInputElement).value;
}

// The defect the round exists for, from the outside. A Codex model can ask for
// words rather than a choice, and every control on this card used to be built
// from the option list — so the operator got a question, no field, no button,
// and fifteen minutes later the model was told they were away.
//
// The assertion that matters is at the *harness*: the app-server's own record
// of what came back to the id it was blocked on, filed under the question's own
// id. A screen assertion would restate the view unit tests, and the two things
// most likely to be wrong here are invisible from the screen — which question
// the words were filed under, and whether they arrived in one piece.
//
// The comma is deliberate. The reply channel carries one free-text string for
// a whole card, and the adapter splits it on `", "` to work out which tapped
// label answered which question; a sentence written by a person is not that,
// and delivering its halves as two answers is a malfunction with no symptom
// the operator could ever see.
runIf('a Codex question with nothing to tap is answered in words, and they reach the harness whole', async () => {
  await story('codex-free-text', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await launchCodex(phone, 'codex-theta');

    say(phone, 'ask-text');
    await phone.until('the question reaches the phone', () => phone.$('[data-approval]'), 25000);
    const questionId = phone.$('[data-approval]')!.getAttribute('data-approval')!;

    // A field to answer in, on a card that used to have nothing on it. Waited
    // on separately from the card itself: a card that arrives and draws no
    // controls is exactly the defect, and it is a different failure from a
    // card that never arrives.
    await phone.until(
      'the card offers somewhere to write the answer',
      () => phone.$(`[data-approval="${questionId}"] input[data-answer-text="0"]`),
      15000,
    );
    // Not a secret question, so it echoes — the flag means what it says rather
    // than "this card came from Codex".
    expect(phone.$(`[data-approval="${questionId}"] input[data-answer-text="0"]`)
      ?.getAttribute('type')).toBe('text');
    expect(phone.$(`[data-approval="${questionId}"] [data-answer-secret]`)).toBeNull();

    const SENTENCE = 'ship it, but hold the announcement until Monday';
    phone.typeInto(`[data-approval="${questionId}"] input[data-answer-text="0"]`, SENTENCE);

    // A second card, answered while the first is half filled in — the one
    // arrival that actually rebuilds the tail under the operator's fingers. A
    // heartbeat does not render at all, and an ordinary trace record is
    // spliced in as a new row and leaves every card alone; only a record the
    // splice path *refuses* redraws them, and an outcome for another request
    // is that record. A story that typed and sent straight away would pass
    // with the rescue that carries typed words across a rebuild deleted.
    say(phone, 'ask-permission');
    await phone.until('the second card reaches the phone', () => phone.$('[data-approve]'), 25000);
    const commandId = phone.all('[data-approval]')
      .map((card) => card.getAttribute('data-approval')!)
      .find((id) => id !== questionId);
    expect(commandId, 'the second card is a different request from the question').toBeTruthy();

    phone.tap('[data-approve]');
    await phone.until(
      'the other card has an outcome, which is what redraws this one',
      () => phone.$(`[data-approval-resolved="${commandId}"]`),
      25000,
    );

    // The rebuild happened and the half-written answer is still there. Read
    // off the input's value: this is the paste an operator would otherwise
    // have had to go and find a second time.
    expect(answerFieldValue(phone, questionId)).toBe(SENTENCE);

    phone.tap(`[data-approval="${questionId}"] [data-answer]`);

    await phone.until(
      'the harness was handed an answer to the question it was blocked on',
      () => answerHandedToHarness(stack, questionId),
      25000,
    );
    // Whole, unsplit, and under the id of the question that asked for words —
    // all three in one comparison, because each of them failing separately
    // produces a differently wrong map and none of them shows on a screen.
    expect(answerHandedToHarness(stack, questionId))
      .toEqual({ 'q-note': { answers: [SENTENCE] } });

    // And the model's own account of what it read, which is the operator's
    // only visible evidence that their words landed. The fixture joins several
    // answers with a separator that is not `", "` precisely so a reply cut at
    // its commas cannot rejoin here into the sentence that was typed.
    await phone.until(
      'the resident says back what it was told',
      () => phone.screen().includes(`text-answer-was: ${SENTENCE}`),
      25000,
    );
  });
}, 180000);

// From `codex-cli 0.153` the model asks through `request_user_input_async`,
// which makes no server request: the question is a message carrying
// `delivery: "async"` and a `questions` list, and the turn ends with it. Before
// the shim read that shape, every such question reached the phone as bulleted
// text and never as a card. The tap has to come back as words in a new turn,
// since nothing on the server is waiting to be replied to.
runIf('a question Codex sends as a message becomes a card, and a tap answers it in a new turn', async () => {
  await story('codex-async-question', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await launchCodex(phone, 'codex-async');

    say(phone, 'ask-async');
    await phone.until(
      'the sent question is drawn as a card with its options',
      () => phone.$('[data-approval] [data-option-key="0:SQLite"]'),
      25000,
    );
    const requestId = phone.$('[data-approval]')!.getAttribute('data-approval')!;

    // One question, so the tap is the answer; there is no Send to press.
    phone.tap(`[data-approval="${requestId}"] [data-option-key="0:SQLite"]`);

    await phone.until(
      'the harness read the tapped option as the answer',
      () => phone.screen().includes('async-answer-was: SQLite'),
      25000,
    );
  });
}, 180000);

// The other half of the same card, and the reason it was worth building: this
// integration had already built the machinery to keep a secret answer out of
// the persisted, broadcast trace, and the answer it protects could not be
// given.
//
// "Appears nowhere" is trivially true of a string that was never sent, so the
// arrival is established first — at the harness, from the journal, exactly as
// the story above does — and only then is the corpus read. The two assertions
// are one measurement: the words got there, and the trace does not carry them.
runIf('a secret answer reaches the harness and is written nowhere', async () => {
  await story('codex-secret', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await launchCodex(phone, 'codex-kappa');

    say(phone, 'ask-secret');
    await phone.until('the question reaches the phone', () => phone.$('[data-approval]'), 25000);
    const requestId = phone.$('[data-approval]')!.getAttribute('data-approval')!;
    await phone.until(
      'the card offers somewhere to write the answer',
      () => phone.$(`[data-approval="${requestId}"] input[data-answer-text="0"]`),
      15000,
    );

    // The flag made it from the app-server's `isSecret`, through the adapter's
    // projection, over the wire and into the field's own type. No unit test
    // spans that: the Rust side ends at the card and the app side begins
    // there, and a field that echoed a pasted credential on a screen in a
    // public place is the failure.
    expect(phone.$(`[data-approval="${requestId}"] input[data-answer-text="0"]`)
      ?.getAttribute('type')).toBe('password');
    expect(phone.$(`[data-approval="${requestId}"] [data-answer-secret]`)?.textContent)
      .toBe('Hidden, and not saved in the conversation.');

    // Short on purpose. A record too large for one frame is delivered as
    // pieces that split the serialized text between them, and a long secret
    // could straddle a cut and be invisible to a substring search while
    // plainly being stored. This is a couple of dozen characters against a
    // budget of tens of kilobytes, so no cut can fall inside it — and
    // `storedText` rejoins the pieces anyway, so the claim does not rest on
    // that arithmetic being right.
    const SECRET = 'sk-walkthrough-7Qv3n2Xb';
    phone.typeInto(`[data-approval="${requestId}"] input[data-answer-text="0"]`, SECRET);
    phone.tap(`[data-approval="${requestId}"] [data-answer]`);

    // Presence, before absence means anything.
    await phone.until(
      'the harness was handed the answer it was blocked on',
      () => answerHandedToHarness(stack, requestId),
      25000,
    );
    expect(answerHandedToHarness(stack, requestId))
      .toEqual({ 'q-secret': { answers: [SECRET] } });

    // Both ends of the exchange have finished writing before the corpus is
    // read: the control plane's own resolution record, and the resident's
    // acknowledgement, which is a record after it. Reading earlier would be
    // asserting that nothing had been written yet.
    await phone.until(
      'the tunnel recorded the outcome',
      () => phone.$(`[data-approval-resolved="${requestId}"]`),
      25000,
    );
    expect(phone.$(`[data-approval-resolved="${requestId}"]`)?.getAttribute('data-approval-outcome'))
      .toBe('answered');
    await phone.until(
      'the resident says it got the answer',
      () => phone.screen().includes('secret-answer-received'),
      25000,
    );

    // The whole corpus, not one field of one record. A per-record assertion
    // measures the record somebody thought of; this measures the property,
    // and it is the shape that catches the *next* site — the one a later round
    // adds without knowing this rule exists.
    const files = traceStoreFiles(stack);
    expect(files.length, 'the trace store has files to search').toBeGreaterThan(0);
    for (const file of files) {
      for (const text of storedText(file)) {
        expect(text.includes(SECRET), `the secret is in ${file}`).toBe(false);
      }
    }
    const log = readFileSync(path.join(stack.dir, 'server.log'), 'utf8');
    expect(log.includes(SECRET), 'the secret is in the server log').toBe(false);

    // And the trace as the operator reads it. The resolution row prints the
    // reply beside the outcome when there is one, so a withheld answer is the
    // difference between this passing and the secret being on the screen the
    // note under the field promised it would not be on.
    expect(phone.screen()).not.toContain(SECRET);
  });
}, 180000);

/* ---------------------------------------------------------------------------
 * A card asking three things, and the one box at the bottom of it.
 * ------------------------------------------------------------------------- */

/** How the Codex adapter marks the operator's card-level note inside a
 *  question's answer list (`CODEX_NOTE_PREFIX`,
 *  `crates/tunel-cp/src/bin/harness/codex/approvals.rs`).
 *
 *  Written out here rather than imported, because this side is TypeScript and
 *  that side is Rust — and written out at all because the marking is the
 *  *whole* mechanism. This response shape is a map from question id to that
 *  question's answers and has no card-level slot; whether the server tolerates
 *  a sibling key beside `answers` is unmeasured on every version, so the note
 *  rides inside an answer list with a sentence saying what it is. A story that
 *  only checked the sentence was present somewhere would pass with the marking
 *  gone, which is the failure this exists to catch. */
const NOTE_MARK =
  '[tunel] A note from the operator about the whole request, not an answer to this question: ';

// The defect this closes, from the outside. A card asking more than one thing
// offered nowhere to type at all — the operator hit it within hours of the last
// deploy, and again while answering this round's own design card. A field per
// question was not the answer: the reply travels back as one joined string with
// nothing in it saying which question a typed piece belongs to, so a per-
// question field would have invited an answer that silently reached the wrong
// question. One box, about the card.
//
// The assertion that matters is at the *harness*, from the journal: whether the
// sentence arrived at all, and whether it arrived as a note or as an answer to
// the first question. Both are invisible from the screen — the phone never
// learns what the question ids were — and the second is the entire point. A
// view test cannot reach either.
runIf('a note written on a three-question card reaches the harness marked as a note', async () => {
  await story('codex-note-box', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await launchCodex(phone, 'codex-mu');

    say(phone, 'ask-three-questions');
    await phone.until('the question reaches the phone', () => phone.$('[data-approval]'), 25000);
    const requestId = phone.$('[data-approval]')!.getAttribute('data-approval')!;

    // Three questions, and the card really is the multi-question shape rather
    // than one question that happens to have arrived — the box is drawn on
    // exactly that condition, so a card of one would make everything below
    // vacuous.
    expect(phone.all(`[data-approval="${requestId}"] .approval-question`).length)
      .toBeGreaterThanOrEqual(3);
    await phone.until(
      'the card offers one box for the card as a whole',
      () => phone.$(`[data-approval="${requestId}"] input[data-answer-note]`),
      15000,
    );
    expect(phone.all(`[data-approval="${requestId}"] input[data-answer-note]`)).toHaveLength(1);
    // And no field per question, which is the shape that was rejected: every
    // question here offers options, so a per-question field would only exist if
    // something had put one there.
    expect(phone.all(`[data-approval="${requestId}"] input[data-answer-text]`)).toHaveLength(0);

    phone.tap(`[data-approval="${requestId}"] [data-option-key="0:Postgres"]`);
    phone.tap(`[data-approval="${requestId}"] [data-option-key="1:Later"]`);

    // A comma in it on purpose. The reply channel carries one free-text string
    // for the whole card and the adapter splits it at `", "` to work out which
    // tapped label answered which question — so a note carried inside the reply
    // arrives here in halves, and this sentence would come back cut.
    const NOTE = 'after the freeze, and tell me before you run the migration';
    phone.typeInto(`[data-approval="${requestId}"] input[data-answer-note]`, NOTE);
    phone.tap(`[data-approval="${requestId}"] [data-answer]`);

    await phone.until(
      'the harness was handed an answer to the card it was blocked on',
      () => answerHandedToHarness(stack, requestId),
      25000,
    );
    const handed = answerHandedToHarness(stack, requestId) as
      Record<string, { answers: string[] }>;

    // What was tapped, under the id of the question it was tapped on, and
    // nothing under the question nobody answered.
    expect(handed['q-when']).toEqual({ answers: ['Later'] });
    expect(handed['q-pool']).toBeUndefined();

    // The note: present, whole, and marked. Filed as an answer it would be a
    // bare string here — indistinguishable from the operator having chosen it —
    // and cut at its comma it would be two entries rather than one.
    const first = handed['q-db']!.answers;
    expect(first[0]).toBe('Postgres');
    expect(first).toHaveLength(2);
    expect(first[1]).toBe(`${NOTE_MARK}${NOTE}`);
    // Stated as its own assertion as well, because it is the requirement and
    // not a detail of the string above: nowhere in what the harness was handed
    // does the sentence stand as an answer in its own right.
    for (const slot of Object.values(handed)) {
      expect(slot.answers).not.toContain(NOTE);
    }

    // And the model's own account of what it read. The fixture joins each
    // question's answers with a separator that is not `", "`, so a reply cut at
    // its commas cannot rejoin here into the sentence that was typed.
    await phone.until(
      'the resident says back what it was told',
      () => phone.screen().includes('three-answers-were:'),
      25000,
    );
    expect(phone.screen()).toContain(`${NOTE_MARK}${NOTE}`);
  });
}, 180000);

/* ---------------------------------------------------------------------------
 * A removal refused over a terminal that may — or may not — hold this thread.
 * ------------------------------------------------------------------------- */

/** The session id the control plane has recorded for a resident, read out of
 *  its own registry file.
 *
 *  Read rather than assumed because it decides whether the story is about
 *  anything at all: a record with no session id is removed with no scan run,
 *  so a Codex resident that never reported a thread would take the story's
 *  refusal away and leave every later assertion describing a different code
 *  path. `registryState` is the same file read the same way; this asks it a
 *  second question the `Stack` has no verb for. */
function recordedSessionId(stack: Stack, modelId: string): string | null {
  const registryPath = path.join(stack.dir, 'residents.json');
  if (!existsSync(registryPath)) return null;
  const raw = JSON.parse(readFileSync(registryPath, 'utf8')) as
    Record<string, { session_id?: string | null }>;
  return raw[modelId]?.session_id ?? null;
}

/** A live stand-in for `codex resume --last` — a terminal the operator opened
 *  on the resident's worktree that names no thread anywhere in its command
 *  line.
 *
 *  Everything about the shape here is load-bearing, because the scan
 *  (`session_in_use`, `crates/tunel-cp/src/daemon/mod.rs`) reads `/proc`
 *  directly rather than matching a pattern against a joined command line:
 *
 *  - **`argv[0]` must be the harness this stack is configured with**, so it is
 *    `FAKE_CODEX` — the same path `codex_bin` names — and not the `sh` that is
 *    really being run. A stand-in that merely mentioned it would be ignored,
 *    which is the whole reason that scan is not a `pgrep -f`.
 *  - **`resume` must be a complete argument**, so it is the script's own name:
 *    `sh resume --last`, run from the directory the file was written into,
 *    puts the word exactly where a real `codex resume` puts its subcommand and
 *    leaves `argv` reading `[codex, resume, --last]` with nothing else in it.
 *  - **No argument may be UUID-shaped**, or the scan reads a thread as having
 *    been named and this becomes somebody else's terminal.
 *  - **The working directory must be the resident's**, which is the only thing
 *    tying this process to that record at all — and is why nothing here needs
 *    a per-story id the way the Rust tests do: `/proc` is shared with every
 *    other story running beside this one, and a stack's own directory is what
 *    keeps one story's stand-in from answering another story's question.
 *
 *  Slept a second at a time rather than once for a minute: killing the shell
 *  abandons whatever it is waiting on, and a single long sleep would outlive
 *  the story as an orphan holding this directory open. */
function spawnUntargetedResume(dir: string): ChildProcess {
  writeFileSync(path.join(dir, 'resume'), 'for _ in $(seq 90); do sleep 1; done\n');
  return spawn('sh', ['resume', '--last'], { argv0: FAKE_CODEX, cwd: dir, stdio: 'ignore' });
}

// The one refusal in this whole path that no other layer can be shown to
// deliver. The daemon test proves the word is chosen; the view test proves a
// sentence exists for it; neither can say whether the word *travels* — and an
// outcome word the app has no branch for is not invisible, it draws the
// generic `Failed (maybe-in-use).` under a pending tone, which
// reads as still waiting for something that has already finished.
//
// The arrangement is the wide clause and only the wide clause: an untargeted
// `codex resume` in the resident's own worktree, naming no thread. The narrow
// rule is asked first and answers `in-use` on anything that names this
// transcript, so a stand-in carrying the session id would produce the definite
// word and this story would be a second copy of one that already exists.
//
// It ends by removing the session for real, with the terminal closed. That is
// not tidiness: without it a story that refused because the daemon was broken
// in some entirely different way — a `forget` that refuses everything — would
// pass every assertion above it.
runIf('a removal refused over a terminal that may hold a Codex thread says so, and says only that', async () => {
  await story('codex-forget-maybe-in-use', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await launchCodex(phone, 'codex-nu');
    const dir = path.join(stack.dir, 'work', 'codex-nu');

    // Down first, and confirmed down: a running resident is refused for being
    // up, under a different word, before any scan is reached.
    phone.slide('[data-stop]');
    await phone.until('the server confirms the stop',
      () => phone.$('[data-stop-result="stopped"]'), 30000);
    expect(stack.registryState(modelId)).toBe('stopped');
    // And it has a transcript a terminal could be holding. With none recorded
    // the removal proceeds unchecked, and the refusal below would be about
    // nothing.
    const sessionId = recordedSessionId(stack, modelId);
    expect(sessionId, 'the stopped Codex record carries a thread id').toBeTruthy();

    const keyboard = spawnUntargetedResume(dir);
    try {
      await phone.until('the stopped conversation gets its header Remove action',
        () => phone.$('[data-session-remove]'), 10000);
      phone.tap('[data-session-remove]');
      await phone.until('the confirmation is up', () => phone.$('[data-confirm-forget]'));
      phone.tap('[data-confirm-yes]');

      // The word itself, on the screen the operator is looking at. This is the
      // join: the daemon chose it, the link carried it, and the app kept it
      // whole rather than collapsing it into the definite word next door.
      await phone.until('the server refuses the removal under the hedged word',
        () => phone.$('[data-forget-result="maybe-in-use"]'), 25000);

      const notice = phone.$('[data-forget-result="maybe-in-use"]')!;
      const said = notice.textContent ?? '';
      // A branch of its own, not the fallback. `Failed (…)` is
      // what an unclassified word draws, and it is what this looked like
      // before the app learned the word — a sentence that names a wire word to
      // a person and tells them nothing to do about it.
      expect(said).not.toContain('Failed (');
      // It says what was found: a terminal, and a Codex session it might be
      // on. Asked of those two facts rather than of the whole sentence, so a
      // copy edit does not fail a story about the wire word — but a sentence
      // that named neither would be no better than the fallback above.
      expect(said).toMatch(/terminal/i);
      expect(said).toMatch(/Codex/);
      // And it claims only what the scan established. The definite sentence
      // says a terminal has *this* session open; nothing here has shown that,
      // and borrowing it was exactly the defect.
      expect(said).not.toMatch(/still has this session open/i);
      expect(said).toMatch(/\bmay\b/);
      // It still names the one thing the operator can go and do.
      expect(said).toContain('Close it');
      // A halt, not a wait: nothing further is coming, and a pending tone here
      // would leave the operator watching a screen that has already finished.
      expect(notice.className).toContain('is-halt');

      // Nothing was removed. The trace is the only account of what the model
      // did, and this refusal is the whole reason it is still there.
      expect(stack.registryState(modelId)).toBe('stopped');
    } finally {
      keyboard.kill('SIGKILL');
    }

    // The terminal is closed, and the very same tap now goes through. This is
    // what makes the refusal above attributable to the process that was
    // standing in that directory rather than to a removal that was never going
    // to work: one arrangement changed, and the answer changed with it.
    await phone.until('the sheet is still open on the refusal',
      () => phone.$('[data-confirm-forget]'), 5000);
    phone.tap('[data-confirm-yes]');
    await phone.until('the session is gone from the authoritative registry',
      () => stack.registryState(modelId) === 'absent', 25000);
    expect(stack.registryState(modelId)).toBe('absent');
    // And the work is untouched, which is the promise the confirmation makes
    // and the reason a refusal here costs a retry rather than a directory.
    expect(existsSync(dir)).toBe(true);
  });
}, 180000);

// The defect this story exists for was found on a phone, in earnest, during a
// real experiment: a card arrived, rendered as though it had already been
// answered, and offered no control to answer it with — while the resident sat
// genuinely blocked behind it. Stopping and picking the session up bought one
// message and then the next card did the same thing.
//
// The cause is entirely invisible from any one process. Codex numbers its
// server requests with a counter that starts again in every process, so a
// pick-up re-issues the id the *previous* process used, while the session's
// trace — which outlives any process — still holds that id's resolution. The
// phone matched the new card to the old outcome.
//
// So the story needs the whole shape: a card answered, the resident's process
// genuinely replaced, and a second card raised by a process whose counter has
// gone back to where the first one started. `handoffResident` is what replaces
// the process the way an operator does.
//
// The assertion is the *buttons*, for the same reason `codex-withdrawn` above
// asserts them: a card carrying the wrong outcome is still a card, and every
// looser check — the screen mentions the command, a card element exists, the
// trace grew — passes on exactly the broken screen the operator was looking at.
runIf('a card raised after a pick-up can still be answered', async () => {
  await story('codex-approval-after-pickup', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await launchCodex(phone, 'codex-delta');

    // The first card, answered, so its outcome is in the trace for good.
    say(phone, 'ask-permission');
    await phone.until('the first card reaches the phone', () => phone.$('[data-approval]'), 25000);
    const first = phone.$('[data-approval]')!.getAttribute('data-approval')!;
    phone.tap('[data-approve]');
    await phone.until('the first outcome is in the trace',
      () => phone.$(`[data-approval-resolved="${first}"]`), 25000);

    // The resident's process is replaced. The trace is not: this is the same
    // session, and everything the first process resolved is still in it.
    stack.handoffResident(modelId);
    await phone.until('the session went to a terminal',
      () => phone.$('[data-state="handed-off"]'), 20000);
    phone.tap('[data-pick-up]');
    await phone.until('the session is a live chat again',
      () => phone.$('[data-session][data-mode="running"]') && phone.$('[data-stop]'), 30000);

    // As at launch, the pickup acknowledgement can precede the shim's
    // connection. Prove a new roundtrip before asking for the second card;
    // a refused chat during that window tests no approval behavior at all.
    await phone.untilTakesMessages(modelId);
    say(phone, 'ready after pickup');
    await phone.until('the picked-up process answers',
      () => phone.screen().includes('echo: ready after pickup'), 20000);

    // A second card, from a process whose request counter has gone back to
    // where the first one started.
    say(phone, 'ask-permission');
    await phone.until('the second card reaches the phone',
      () => phone.all('[data-approval]').length > 1, 25000);
    // Found by position and not by id, deliberately. The defect *is* the two
    // cards sharing an id, so a lookup keyed on the id being new would fail
    // one assertion early and never reach the operator's actual symptom — a
    // card on the screen with nothing on it to press.
    const cards = phone.all('[data-approval]');
    const card = cards[cards.length - 1]!;

    // The symptom, asserted as the thing that was wrong. Drawn as already
    // decided, this card carries no button at all and the resident waits out
    // its fifteen minutes behind it.
    expect(card.querySelector('[data-approve]'),
      `the card after a pick-up offers no way to answer it: ${card.textContent?.slice(0, 300)}`)
      .toBeTruthy();

    // And it is genuinely a second card rather than the first one redrawn —
    // the cause, checked after the symptom so the symptom is what a failure
    // reports.
    const second = card.getAttribute('data-approval')!;
    expect(second, 'the second card reused the first card\'s id').not.toBe(first);

    // Answering it releases the resident, which is what a live button is for:
    // a button wired to nothing would pass the check above.
    (card.querySelector('[data-approve]') as HTMLElement).click();
    await phone.until('the resident was let go a second time',
      () => phone.$(`[data-approval-resolved="${second}"]`), 25000);
  });
}, 180000);

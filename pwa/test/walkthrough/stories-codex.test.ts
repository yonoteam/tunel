// @vitest-environment jsdom
//
// Exercise phone launch through real tunnel, control plane and shim JSON-RPC
// against `fixtures/fake-codex.mjs`. Separate adapter and view tests cannot
// establish that choosing Codex produces a resident that answers.
// Keep this file separate so vitest can run it concurrently with other stories.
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


/** Select Codex through the phone launch controls. The CLI supports
 * `--harness`, but using it here would bypass the screen under test.
 * Return the model ID from the opened session. */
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

/** A composer establishes navigation, not app-server readiness. Wait for
 * `running` before chat because the daemon acknowledges launch before shim
 * registration and refuses early chat without queueing. Require a reply to
 * establish handshake, `thread/start` and turn execution. */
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

function say(phone: Phone, text: string): void {
  phone.typeInto('[data-chat]', text);
  phone.slide('[data-send]');
}


// Check both harness identity on the activity map and a reply rendered from
// Codex records after app-server transport, projection, storage and delivery.
runIf('a session launched as Codex says so on the map, and answers', async () => {
  await story('codex-launch', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await launchCodex(phone, 'codex-alpha');

    // Send again after launch settles so the response cannot be launch output.
    say(phone, 'hello there');
    await phone.until('the resident answers what was typed',
      () => phone.screen().includes('echo: hello there'), 20000);

    // Read harness identity from this resident's row. A screen-wide "Codex"
    // match could instead come from the launch chooser.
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

// Codex approvals are JSON-RPC server-to-client requests. The turn blocks
// on a response to that request ID, with `accept` or `decline` encoded per
// method. Check visible controls and what the harness receives.
runIf('a Codex resident blocked on a command asks the phone, and a tap lets it go', async () => {
  await story('codex-approval', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await launchCodex(phone, 'codex-beta');

    say(phone, 'ask-permission');
    await phone.until('the card reaches the phone', () => phone.$('[data-approval]'), 25000);
    const requestId = phone.$('[data-approval]')!.getAttribute('data-approval')!;

    // Check command text within the card. A screen-wide match could find
    // the traced command beside a card that hides the authority being requested.
    expect(phone.$(`[data-approval="${requestId}"]`)?.textContent).toContain('rm -rf build');

    // The fixture cannot continue this turn before a response to its request
    // ID. Card presence alone does not establish that the turn is blocked.
    expect(phone.screen()).not.toContain('decision-was-');

    phone.tap('[data-approve]');

    // Require the harness report of `accept`. The screen cannot distinguish
    // a correct approval from a decision encoded incorrectly downstream.
    await phone.until('the resident was let go',
      () => phone.screen().includes('decision-was-accept'), 25000);
    // Require command completion as well as a decision receipt.
    await phone.until('the command the question was about completed',
      () => phone.screen().includes('command: rm -rf build — completed, exit 0'), 25000);

    // The recorded outcome must also disable further decisions.
    await phone.until('the outcome is in the trace',
      () => phone.$(`[data-approval-resolved="${requestId}"]`), 25000);
    expect(phone.$(`[data-approval-resolved="${requestId}"]`)?.getAttribute('data-approval-outcome'))
      .toBe('allowed');
    expect(phone.$('[data-approve]')).toBeNull();
  });
}, 120000);

// The notification `serverRequest/resolved` withdraws unanswered requests
// on turn end or interruption. Without adapter, outcome and renderer
// support, a card could remain answerable until expiry for a nonexistent
// request. Check both buttons: `parseApprovalResolved` rejects unknown
// outcomes, and a looser card-presence check can miss active stale controls.
runIf('a card the harness withdraws stops asking', async () => {
  await story('codex-withdrawn', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await launchCodex(phone, 'codex-gamma');

    say(phone, 'ask-permission');
    await phone.until('the card reaches the phone', () => phone.$('[data-approval]'), 25000);
    const requestId = phone.$('[data-approval]')!.getAttribute('data-approval')!;
    // Establish both controls before withdrawal so their disappearance is meaningful.
    expect(phone.$('[data-approve]')).not.toBeNull();
    expect(phone.$('[data-decline]')).not.toBeNull();

    // Withdraw without answering or expiring the question.
    say(phone, 'withdraw-it');

    // Check button removal before the outcome record so failure reports the
    // user-visible defect. Either remaining button could send to a withdrawn ID.
    await phone.until('the card stops offering a decision',
      () => phone.$('[data-approve]') === null && phone.$('[data-decline]') === null, 25000);

    expect(phone.$(`[data-approval-resolved="${requestId}"]`)?.getAttribute('data-approval-outcome'))
      .toBe('withdrawn');
    // Distinguish withdrawal from expiry, which reports an absent operator.
    expect(phone.screen()).toContain('the resident withdrew the question before it was answered');

    // Read the card's closure text separately from the trace footnote. A
    // page-wide check could pass on that footnote while the card falsely
    // claims someone answered.
    const closed = phone.$(`[data-approval="${requestId}"] [data-approval-closed]`);
    expect(closed?.textContent).toBe('Withdrawn before anyone answered.');
    // Explicitly reject a claim that the withdrawn question was answered.
    expect(closed?.textContent).not.toContain('already answered');
  });
}, 120000);

// Keep `turn/interrupt` off the hard-stop path. A hostile harness must not
// weaken stop confirmation. The production launcher freezes, kills and thaws
// the unit before confirming exit. Exercise the same slider and launcher stop
// path as Claude, with acknowledgement only after confirmed exit and a
// matching registry state.
runIf('stopping a Codex resident is confirmed down', async () => {
  await story('codex-stop', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await launchCodex(phone, 'codex-delta');

    phone.slide('[data-stop]');
    await phone.until('the server confirms the stop',
      () => phone.$('[data-stop-result="stopped"]'), 30000);
    await phone.until('the session offers to be picked up', () => phone.$('[data-pick-up]'), 15000);
    // Require authoritative `stopped`, which permits resume and removal.
    // An unconfirmed exit yields `unreachable` and does not authorize either.
    expect(stack.registryState(modelId)).toBe('stopped');
  });
}, 120000);


/** The expected initialize opt-outs are independent of the sent list in
 * `codex/session.rs`. Deriving expectations from the request would accept
 * any list, including an incorrect one. */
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

// Read opt-outs from the fixture journal. Neither trace silence nor absence
// of errors establishes that the request is correct: unsupported parameters
// can be ignored. Without opt-outs, per-token records can exhaust a spool
// sized for complete harness records without explaining the cause.
runIf('the handshake opts out of the delta stream, and keeps the turn markers', async () => {
  await story('codex-handshake', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await launchCodex(phone, 'codex-epsilon');

    // Select the process that started a thread. Model-list probes initialize
    // an earlier short-lived Codex process, which must not satisfy this check.
    const journal = stack.codexJournal();
    const residentPid = journal.find((e) => e.method === 'thread/start')?.pid;
    const initialize = journal.find((e) => e.method === 'initialize' && e.pid === residentPid);
    if (!initialize) {
      throw new Error(`no initialize reached the app-server; the journal reads: ${JSON.stringify(stack.codexJournal()).slice(0, 600)}`);
    }
    const params = initialize.params as { capabilities?: { optOutNotificationMethods?: unknown } };
    const sent = params.capabilities?.optOutNotificationMethods;
    expect(sent).toEqual(OPTED_OUT);

    // Preserve turn notifications: they provide the active turn ID required
    // by `turn/steer`. Opting out would allow the first message but break
    // messages sent into an active turn.
    expect(sent).not.toContain('turn/started');
    expect(sent).not.toContain('turn/completed');

    // Check output as well as requested opt-outs because the server may ignore
    // parameters. This assertion checks the rendered reply for delta output.
    say(phone, 'hello there');
    await phone.until('the resident answers', () => phone.screen().includes('echo: hello there'), 20000);
    expect(phone.screen()).not.toContain('delta');
  });
}, 120000);


/** Read only `data-imported` rows to distinguish keyboard history from live
 * records. A screen-wide text match would pass if imported words were
 * incorrectly presented as delivered live by the tunnel. */
function importedText(phone: Phone): string {
  return phone.all('[data-imported]').map((row) => row.textContent ?? '').join('\n');
}

/** The helper counts matching rows rather than string occurrences. A phrase can appear
 * twice in one row without duplicate import. */
function importedRowsSaying(phone: Phone, phrase: string): number {
  return phone.all('[data-imported]').filter((row) => (row.textContent ?? '').includes(phrase)).length;
}

/** The helper uses the phone pick-up control to send the signed resume as an enrolled device. */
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

// Exercise history import across app-server resume, shim forwarding, cursor,
// store, link and renderer. Component tests can pass without delivering
// keyboard history to a phone.
//
// The fixture's `at-the-keyboard` trigger appends history without emitting
// its turn notifications. Only resume-history import can deliver those words.
runIf('a Codex session picked back up carries what was said at the keyboard', async () => {
  await story('codex-keyboard-account', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await launchCodex(phone, 'codex-zeta');

    // Await the acknowledgement written after history persistence. Stopping
    // earlier could leave no durable keyboard turn to import.
    say(phone, 'at-the-keyboard fence-line');
    await phone.until(
      'the thread has gained a turn the tunnel never saw',
      () => phone.screen().includes('arranged-held-turn fence-line'),
      25000,
    );

    await stopAndPickUp(phone);

    // Require both prompt and reply in imported rows so the reply retains
    // the question that gave it context.
    await phone.until(
      'what was said at the keyboard is in the trace, marked imported',
      () => importedText(phone).includes('at the keyboard I answered: fence-line'),
      30000,
    );
    expect(importedText(phone)).toContain('at the keyboard I said: fence-line');

    // Resume returns the whole thread. The live-turn bound must exclude
    // `echo: still there` from history attributed to keyboard use.
    expect(importedText(phone)).not.toContain('echo: still there');
  });
}, 180000);

// A second resume returns the whole thread again. The durable `import_owed`
// state and import cursor must prevent duplicate keyboard-history rows.
//
// Send no intervening turn: its completion would advance `last_seen_turn_id`
// past the imported turn and hide a missing cursor. Removing the cursor
// with that intervening turn was measured to leave the test passing.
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
    // Wait for the second `resumed` marker. Codex defers that marker until
    // `HeldDone` processing imports the period, so only then can a negative
    // duplicate check establish that the second import has completed.
    await phone.until(
      'the second pick-up has been accounted for',
      () => phone.all('[data-lifecycle="resumed"]').length >= 2,
      30000,
    );

    // Reopen to read store-backed replay. A duplicate stored without live
    // delivery would otherwise escape the assertion.
    phone.tap('[data-back]');
    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 15000);
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'), 15000);
    await phone.until(
      'the replayed account carries the keyboard period',
      () => importedText(phone).includes('at the keyboard I answered: gate-post'),
      25000,
    );

    expect(importedRowsSaying(phone, 'at the keyboard I answered: gate-post')).toBe(1);
    expect(importedRowsSaying(phone, 'at the keyboard I said: gate-post')).toBe(1);
  });
}, 240000);


/** Read the fixture journal by request ID to establish what reached the
 * harness. Screen state, signatures and daemon records can all be correct
 * while the adapter splits a sentence or assigns it to the wrong question. */
function answerHandedToHarness(stack: Stack, cardId: string): unknown | null {
  // Remove the process-epoch prefix before matching the harness ID. Codex
  // restarts its request counter per process, while trace resolutions persist
  // across pick-up. The prefix prevents new cards matching old resolutions
  // and is never sent back to the harness.
  const wireId = cardId.includes('.') ? cardId.slice(cardId.indexOf('.') + 1) : cardId;
  const line = stack.codexJournal()
    .filter((e) => e.answerTo !== undefined && String(e.answerTo) === wireId)
    .pop();
  if (!line) return null;
  const result = line.result as { answers?: unknown } | null;
  return result?.answers ?? null;
}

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

/** Search raw file bytes and records rejoined by sequence. The store's
 * `split_record` splits serialized text across frames with the same sequence,
 * so a substring crossing a split is absent from each raw piece. Retain raw
 * search too, to cover storage shapes this reassembly does not recognize.
 * Use `chunk` for pieces and the whole line for other records. */
function storedText(file: string): string[] {
  const raw = readFileSync(file, 'utf8');
  const bySeq = new Map<number, string[]>();
  for (const line of raw.split('\n')) {
    if (line.trim().length === 0) continue;
    let frame: { seq?: number; part?: number; body?: { chunk?: unknown } };
    try {
      frame = JSON.parse(line) as typeof frame;
    } catch {
      continue; // raw-byte search still covers a partial trailing append
    }
    const seq = typeof frame.seq === 'number' ? frame.seq : -1;
    const chunk = typeof frame.body?.chunk === 'string' ? frame.body.chunk : line;
    const pieces = bySeq.get(seq) ?? [];
    pieces[typeof frame.part === 'number' ? frame.part : pieces.length] = chunk;
    bySeq.set(seq, pieces);
  }
  return [raw, ...Array.from(bySeq.values()).map((pieces) => pieces.join(''))];
}

/** Read the input value because `textContent` omits input contents, including
 * password fields. */
function answerFieldValue(phone: Phone, requestId: string, at = 0): string | null {
  const field = phone.$(`[data-approval="${requestId}"] input[data-answer-text="${at}"]`);
  return field === null ? null : (field as HTMLInputElement).value;
}

// Questions without options must offer free text and send it under the
// correct question ID. Building controls only from options left a blank
// card until expiry falsely reported the operator absent.
//
// Check the harness journal because question assignment and sentence splitting
// are invisible on the screen. Include a comma: option replies use `", "`
// separators, while a typed sentence must remain one answer.
runIf('a Codex question with nothing to tap is answered in words, and they reach the harness whole', async () => {
  await story('codex-free-text', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await launchCodex(phone, 'codex-theta');

    say(phone, 'ask-text');
    await phone.until('the question reaches the phone', () => phone.$('[data-approval]'), 25000);
    const questionId = phone.$('[data-approval]')!.getAttribute('data-approval')!;

    // Wait for the input separately from card arrival to distinguish missing
    // controls from a missing card.
    await phone.until(
      'the card offers somewhere to write the answer',
      () => phone.$(`[data-approval="${questionId}"] input[data-answer-text="0"]`),
      15000,
    );
    // Only `isSecret` should select password masking, rather than Codex origin.
    expect(phone.$(`[data-approval="${questionId}"] input[data-answer-text="0"]`)
      ?.getAttribute('type')).toBe('text');
    expect(phone.$(`[data-approval="${questionId}"] [data-answer-secret]`)).toBeNull();

    const SENTENCE = 'ship it, but hold the announcement until Monday';
    phone.typeInto(`[data-approval="${questionId}"] input[data-answer-text="0"]`, SENTENCE);

    // Resolve a second card during editing to force tail reconstruction.
    // Heartbeats do not render and ordinary trace appends splice rows without
    // rebuilding cards. Another request's outcome forces the path that must
    // carry the typed answer into the rebuilt card.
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

    // Read the input value after reconstruction to verify draft preservation.
    expect(answerFieldValue(phone, questionId)).toBe(SENTENCE);

    phone.tap(`[data-approval="${questionId}"] [data-answer]`);

    await phone.until(
      'the harness was handed an answer to the question it was blocked on',
      () => answerHandedToHarness(stack, questionId),
      25000,
    );
    // Check question ID, whole sentence and single-answer structure together.
    // Each can fail without changing the phone's displayed sentence.
    expect(answerHandedToHarness(stack, questionId))
      .toEqual({ 'q-note': { answers: [SENTENCE] } });

    // The fixture joins answers with a separator other than `", "`, so
    // split answers cannot reconstruct the typed sentence in the visible echo.
    await phone.until(
      'the resident says back what it was told',
      () => phone.screen().includes(`text-answer-was: ${SENTENCE}`),
      25000,
    );
  });
}, 180000);

// Starting with `codex-cli 0.153`, `request_user_input_async` emits a message
// with `delivery: "async"` and `questions`, then ends the turn without a
// server request. Project it as a card and send the answer as a new turn.
// Otherwise the question renders only as bulleted text with no answer control.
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

    // A single-question option tap sends immediately, without a separate Send.
    phone.tap(`[data-approval="${requestId}"] [data-option-key="0:SQLite"]`);

    await phone.until(
      'the harness read the tapped option as the answer',
      () => phone.screen().includes('async-answer-was: SQLite'),
      25000,
    );
  });
}, 180000);

// Establish harness receipt before searching for secret leakage. An unsent
// secret would trivially pass every absence check. Then require its absence
// from persisted trace, server log and screen.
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

    // Check that app-server `isSecret` becomes a password field through
    // adapter projection and transport. Component tests alone would miss
    // a credential echoed by a field rendered without the flag.
    expect(phone.$(`[data-approval="${requestId}"] input[data-answer-text="0"]`)
      ?.getAttribute('type')).toBe('password');
    expect(phone.$(`[data-approval="${requestId}"] [data-answer-secret]`)?.textContent)
      .toBe('Hidden, and not saved in the conversation.');

    // Use a short secret to reduce the chance of a serialized-frame split.
    // The helper `storedText` also rejoins pieces so leakage detection does
    // not depend on that assumption.
    const SECRET = 'sk-walkthrough-7Qv3n2Xb';
    phone.typeInto(`[data-approval="${requestId}"] input[data-answer-text="0"]`, SECRET);
    phone.tap(`[data-approval="${requestId}"] [data-answer]`);

    // Establish actual harness delivery before checking trace exclusion.
    await phone.until(
      'the harness was handed the answer it was blocked on',
      () => answerHandedToHarness(stack, requestId),
      25000,
    );
    expect(answerHandedToHarness(stack, requestId))
      .toEqual({ 'q-secret': { answers: [SECRET] } });

    // Wait for the control-plane resolution and the later harness acknowledgement
    // before searching storage, rather than checking before writes complete.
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

    // Search every trace-store file to detect leakage outside the expected
    // resolution record, including future storage sites.
    const files = traceStoreFiles(stack);
    expect(files.length, 'the trace store has files to search').toBeGreaterThan(0);
    for (const file of files) {
      for (const text of storedText(file)) {
        expect(text.includes(SECRET), `the secret is in ${file}`).toBe(false);
      }
    }
    const log = readFileSync(path.join(stack.dir, 'server.log'), 'utf8');
    expect(log.includes(SECRET), 'the secret is in the server log').toBe(false);

    // Check the rendered trace too: resolution rows normally include reply text.
    expect(phone.screen()).not.toContain(SECRET);
  });
}, 180000);


/** Mirror `CODEX_NOTE_PREFIX` from `codex/approvals.rs`. The response maps
 * question IDs to answer lists without a card-level note field. Encode the
 * note as a labeled entry in an answer list. Whether the server accepts a
 * sibling field beside `answers` has not been measured on any version.
 * Check the prefix as well as the note text so an unlabeled note cannot be
 * mistaken for a chosen answer. */
const NOTE_MARK =
  '[tunel] A note from the operator about the whole request, not an answer to this question: ';

// Multi-question cards need one card-level note box. The joined reply carries
// no question identity for typed fragments, so per-question free text could
// reach the wrong question. Verify at the harness that the note arrives
// marked as applying to the card, rather than as an answer to its first question.
runIf('a note written on a three-question card reaches the harness marked as a note', async () => {
  await story('codex-note-box', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await launchCodex(phone, 'codex-mu');

    say(phone, 'ask-three-questions');
    await phone.until('the question reaches the phone', () => phone.$('[data-approval]'), 25000);
    const requestId = phone.$('[data-approval]')!.getAttribute('data-approval')!;

    // Establish the multi-question condition that renders the card-level note box.
    expect(phone.all(`[data-approval="${requestId}"] .approval-question`).length)
      .toBeGreaterThanOrEqual(3);
    await phone.until(
      'the card offers one box for the card as a whole',
      () => phone.$(`[data-approval="${requestId}"] input[data-answer-note]`),
      15000,
    );
    expect(phone.all(`[data-approval="${requestId}"] input[data-answer-note]`)).toHaveLength(1);
    // These questions offer options, so no per-question text input should appear.
    expect(phone.all(`[data-approval="${requestId}"] input[data-answer-text]`)).toHaveLength(0);

    phone.tap(`[data-approval="${requestId}"] [data-option-key="0:Postgres"]`);
    phone.tap(`[data-approval="${requestId}"] [data-option-key="1:Later"]`);

    // Include a comma to detect a note incorrectly placed in the option reply,
    // which the adapter splits at `", "`.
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

    // Require selected labels under their question IDs and no entry for
    // the unanswered question.
    expect(handed['q-when']).toEqual({ answers: ['Later'] });
    expect(handed['q-pool']).toBeUndefined();

    // Require one whole, labeled note entry. A bare entry would imply a
    // selected answer, and comma splitting would create extra entries.
    const first = handed['q-db']!.answers;
    expect(first[0]).toBe('Postgres');
    expect(first).toHaveLength(2);
    expect(first[1]).toBe(`${NOTE_MARK}${NOTE}`);
    // Exclude an unlabeled copy from every question's answer list.
    for (const slot of Object.values(handed)) {
      expect(slot.answers).not.toContain(NOTE);
    }

    // Use the fixture's distinct answer separator to detect comma-split notes
    // in the visible response too.
    await phone.until(
      'the resident says back what it was told',
      () => phone.screen().includes('three-answers-were:'),
      25000,
    );
    expect(phone.screen()).toContain(`${NOTE_MARK}${NOTE}`);
  });
}, 180000);


/** The test requires a recorded session ID before testing holder refusal. Without
 * one, removal skips the process scan, so the story would exercise a
 * different path. Read it from the authoritative registry. */
function recordedSessionId(stack: Stack, modelId: string): string | null {
  const registryPath = path.join(stack.dir, 'residents.json');
  if (!existsSync(registryPath)) return null;
  const raw = JSON.parse(readFileSync(registryPath, 'utf8')) as
    Record<string, { session_id?: string | null }>;
  return raw[modelId]?.session_id ?? null;
}

/** Reproduce an untargeted `codex resume --last` in the resident worktree.
 * The `/proc` scanner in `session_in_use` requires all of these conditions:
 *
 * - Set `argv[0]` to the configured `FAKE_CODEX` path. A mere mention of it
 *   elsewhere in the command line does not match.
 * - Use `resume` as a complete argument. Naming the shell script `resume`
 *   produces `[codex, resume, --last]`.
 * - Include no UUID-shaped argument, which would name a specific thread.
 * - Use the resident working directory, separating this fixture from
 *   other stacks in the shared process table.
 *
 * Use one-second sleeps so a shell killed during teardown cannot leave
 * a minute-long sleep process retaining the directory. */
function spawnUntargetedResume(dir: string): ChildProcess {
  writeFileSync(path.join(dir, 'resume'), 'for _ in $(seq 90); do sleep 1; done\n');
  return spawn('sh', ['resume', '--last'], { argv0: FAKE_CODEX, cwd: dir, stdio: 'ignore' });
}

// Exercise `maybe-in-use` through daemon, link and renderer. An unclassified
// outcome renders generic `Failed (maybe-in-use).` with a pending tone.
// Use an untargeted resume in the resident directory: a named session
// would instead trigger the narrow `in-use` rule.
//
// Close the holder and require successful removal afterward. Otherwise a
// server refusing every removal could pass all refusal assertions.
runIf('a removal refused over a terminal that may hold a Codex thread says so, and says only that', async () => {
  await story('codex-forget-maybe-in-use', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await launchCodex(phone, 'codex-nu');
    const dir = path.join(stack.dir, 'work', 'codex-nu');

    // Stop first because running-state refusal precedes holder scanning.
    phone.slide('[data-stop]');
    await phone.until('the server confirms the stop',
      () => phone.$('[data-stop-result="stopped"]'), 30000);
    expect(stack.registryState(modelId)).toBe('stopped');
    // Require a session ID so removal performs the holder scan.
    const sessionId = recordedSessionId(stack, modelId);
    expect(sessionId, 'the stopped Codex record carries a thread id').toBeTruthy();

    const keyboard = spawnUntargetedResume(dir);
    try {
      await phone.until('the stopped conversation gets its header Remove action',
        () => phone.$('[data-session-remove]'), 10000);
      phone.tap('[data-session-remove]');
      await phone.until('the confirmation is up', () => phone.$('[data-confirm-forget]'));
      phone.tap('[data-confirm-yes]');

      // Require the distinct `maybe-in-use` outcome through to the screen.
      await phone.until('the server refuses the removal under the hedged word',
        () => phone.$('[data-forget-result="maybe-in-use"]'), 25000);

      const notice = phone.$('[data-forget-result="maybe-in-use"]')!;
      const said = notice.textContent ?? '';
      // Exclude the unclassified fallback, which exposes a wire word without
      // a useful instruction.
      expect(said).not.toContain('Failed (');
      // Check the terminal and harness facts without coupling to the full sentence.
      expect(said).toMatch(/terminal/i);
      expect(said).toMatch(/Codex/);
      // Require uncertainty: this scan cannot establish that the terminal
      // holds this particular session.
      expect(said).not.toMatch(/still has this session open/i);
      expect(said).toMatch(/\bmay\b/);
      // Keep an actionable instruction with the refusal.
      expect(said).toContain('Close it');
      // Use a final refusal tone because no further outcome is pending.
      expect(notice.className).toContain('is-halt');

      // Preserve the stopped registry record and its trace after refusal.
      expect(stack.registryState(modelId)).toBe('stopped');
    } finally {
      keyboard.kill('SIGKILL');
    }

    // Retry after closing only the terminal. A changed outcome attributes
    // the earlier refusal to the holder rather than general removal failure.
    await phone.until('the sheet is still open on the refusal',
      () => phone.$('[data-confirm-forget]'), 5000);
    phone.tap('[data-confirm-yes]');
    await phone.until('the session is gone from the authoritative registry',
      () => stack.registryState(modelId) === 'absent', 25000);
    expect(stack.registryState(modelId)).toBe('absent');
    // Removal must preserve the working directory as promised by confirmation.
    expect(existsSync(dir)).toBe(true);
  });
}, 180000);

// After pick-up, Codex restarts its request counter while trace resolutions
// persist. Matching a new card to the old outcome rendered it answered
// without controls while the resident remained blocked.
//
// Answer one card, replace the process through handoff, and request another
// with the restarted counter. Check active buttons first because card
// presence, command text and trace growth all pass in the broken state.
runIf('a card raised after a pick-up can still be answered', async () => {
  await story('codex-approval-after-pickup', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await launchCodex(phone, 'codex-delta');

    // Persist the first resolution before replacing the process.
    say(phone, 'ask-permission');
    await phone.until('the first card reaches the phone', () => phone.$('[data-approval]'), 25000);
    const first = phone.$('[data-approval]')!.getAttribute('data-approval')!;
    phone.tap('[data-approve]');
    await phone.until('the first outcome is in the trace',
      () => phone.$(`[data-approval-resolved="${first}"]`), 25000);

    // Retain the trace while replacing the resident process.
    stack.handoffResident(modelId);
    await phone.until('the session went to a terminal',
      () => phone.$('[data-state="handed-off"]'), 20000);
    phone.tap('[data-pick-up]');
    await phone.until('the session is a live chat again',
      () => phone.$('[data-session][data-mode="running"]') && phone.$('[data-stop]'), 30000);

    // Pick-up acknowledgement can precede shim registration. Establish a
    // new reply before requesting approval so early-chat refusal cannot
    // be mistaken for approval failure.
    await phone.untilTakesMessages(modelId);
    say(phone, 'ready after pickup');
    await phone.until('the picked-up process answers',
      () => phone.screen().includes('echo: ready after pickup'), 20000);

    // The replacement restarts its request counter at the original value.
    say(phone, 'ask-permission');
    await phone.until('the second card reaches the phone',
      () => phone.all('[data-approval]').length > 1, 25000);
    // Select by position so duplicate IDs still reach the button assertion,
    // which reproduces the visible symptom instead of failing on ID lookup.
    const cards = phone.all('[data-approval]');
    const card = cards[cards.length - 1]!;

    // A card matched to the old resolution offers no button and leaves the
    // resident blocked until expiry.
    expect(card.querySelector('[data-approve]'),
      `the card after a pick-up offers no way to answer it: ${card.textContent?.slice(0, 300)}`)
      .toBeTruthy();

    // Check distinct identity after the visible symptom so failure reports
    // the unusable card first.
    const second = card.getAttribute('data-approval')!;
    expect(second, 'the second card reused the first card\'s id').not.toBe(first);

    // Activate the surviving button to detect a present but disconnected control.
    (card.querySelector('[data-approve]') as HTMLElement).click();
    await phone.until('the resident was let go a second time',
      () => phone.$(`[data-approval-resolved="${second}"]`), 25000);
  });
}, 180000);

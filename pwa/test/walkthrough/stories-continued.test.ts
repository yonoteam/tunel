// @vitest-environment jsdom
//
// Keep these walkthroughs in a separate file so vitest can run them
// concurrently with `stories.test.ts`. Stories within one file run sequentially.
import { test, expect } from 'vitest';
import { existsSync, readFileSync } from 'node:fs';
import { spawn } from 'node:child_process';
import path from 'node:path';
import { binariesBuilt, until, type Stack } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';
import { Conn, type ConnEvent, type Transport } from '../../src/conn.js';
import { generateDeviceKeys, signedBody, type DeviceKeys } from '../../src/identity.js';
import { TraceCache } from '../../src/cache.js';
import { PROTO_V, type Frame } from '../../src/wire.js';
import { wsTransport } from '../integration/ws-transport.js';
import { testWindow } from '../helpers/test-window.js';

/** Wait past the next animation frame. The app coalesces redraws through
 * `render-schedule.ts`, so previously scheduled redraws run before this callback
 * and screen assertions can observe their results. */
function nextAnimationFrame(): Promise<void> {
  return new Promise((resolve) => { requestAnimationFrame(() => resolve()); });
}

/** Mirror `STARTUP_DEADLINE_MS` in the daemon: a Starting row must transition
 * by that deadline. */
const STARTUP_DEADLINE_MS = 60_000;

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));
runIf('a resident whose death cannot be confirmed offers a stop, not a pick up', async () => {
  await story('unreachable-offers-stop', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await stack.startResident('iota');
    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);

    // Wait for `running`. A Starting resident's lost shim does not transition
    // until the startup deadline. Registration written after spawn can also
    // refuse the first dial, leaving a listed row Starting during redial.
    await phone.until(
      'the row reads running',
      () => phone.$(`[data-model="${modelId}"] [data-state="running"]`),
      STARTUP_DEADLINE_MS,
    );

    // Remove launcher evidence and end the shim so exit cannot be confirmed.
    // Treating this as stopped could permit pick-up while another process
    // still writes the transcript.
    stack.strandResident(modelId);
    await phone.until(
      'the row says the resident cannot be confirmed down',
      () => phone.$(`[data-model="${modelId}"] [data-state="unreachable"]`),
      30000,
    );
    expect(stack.registryState(modelId)).toBe('unreachable');

    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));
    // Only Stop can resolve uncertain liveness. Pick-up risks a second writer,
    // while no control would leave the session permanently unreachable.
    expect(phone.$('[data-stop]')).not.toBeNull();
    expect(phone.$('[data-pick-up]')).toBeNull();

    // Exercise the recovery action rather than only checking control presence.
    phone.slide('[data-stop]');
    await phone.until(
      'the server answers the stop',
      () => phone.$('[data-stop-result="not-found"]'),
      25000,
    );
    expect(phone.screen()).toContain('Nothing was running to stop');
    // Confirmed `stopped` must replace Stop with pick-up on screen.
    await phone.until('the settled session offers to be picked up', () => phone.$('[data-pick-up]'), 20000);
    expect(phone.$('[data-stop]')).toBeNull();
    expect(stack.registryState(modelId)).toBe('stopped');
  });
}, 120000);

/** Delay initial harness output long enough to list, open and attempt chat.
 * This makes a missing readiness wait fail consistently rather than under load only. */
const SLOW_START_MS = 3000;

/** Chat before shim connection is refused without queueing. Hold the harness
 * silent so removing `untilTakesMessages` reliably reproduces that refusal. */
runIf('a message sent to a freshly started resident reaches it, however slowly it starts', async () => {
  process.env.FAKE_CLAUDE_START_DELAY_MS = String(SLOW_START_MS);
  try {
    await story('first-send-slow-start', async (stack) => {
      const phone = new Phone(stack);
      await phone.open();
      const modelId = await stack.startResident('slow');
      await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);
      phone.openResident(modelId);
      await phone.until('the session screen is open', () => phone.$('[data-chat]'));

      await phone.untilTakesMessages(modelId);
      phone.typeInto('[data-chat]', 'hello after a slow start');
      phone.slide('[data-send]');

      await phone.until(
        'the resident answers the message',
        () => phone.screen().includes('echo: hello after a slow start')
          || phone.screen().includes('session not connected'),
        20000,
      );
      expect(phone.screen()).not.toContain('session not connected');
      expect(phone.screen()).toContain('echo: hello after a slow start');
    });
  } finally {
    delete process.env.FAKE_CLAUDE_START_DELAY_MS;
  }
}, 120000);

/** Reproduce resident output during cellular interruption, where a phone
 * showed a partial turn without a gap or error despite successful publication.
 * Read storage before screen to distinguish lost records from failed delivery.
 * Never reopen the session: from-zero replay would repair the screen and hide
 * the reconnect defect. */
runIf('a turn spoken while the link is away is not lost in silence', async () => {
  await story('records-while-away', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await stack.startResident('omega');

    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));

    await phone.untilTakesMessages(modelId);
    // Delay the fixture reply by one second so all turn output occurs
    // during the outage rather than racing socket close.
    phone.typeInto('[data-chat]', 'speak-in-a-moment');
    phone.slide('[data-send]');
    // Wait for the traced user message before closing. A close in the send
    // tick can discard the message and leave no resident output to test.
    await phone.until(
      'the message has reached the resident',
      () => phone.$('.tline.is-user:not(.is-undelivered)'),
      15000,
    );
    // Count pre-outage gaps separately. An opening tail can arrive after the
    // user line and announce older history, which does not account for outage loss.
    const gapMarkers = (screen: string): number => (screen.match(/Show \d+ earlier/g) ?? []).length;
    const gapsBefore = gapMarkers(phone.screen());
    const reconnectsBefore = phone.connectionTransitions('live');
    await phone.holdLinkDown(4000);

    // Establish persistence before attributing missing text to phone delivery.
    const traceFile = path.join(stack.dir, 'traces', `trace%2F${modelId}.jsonl`);
    const stored = (): string => (existsSync(traceFile) ? readFileSync(traceFile, 'utf8') : '');
    await until('the turn spoken into the outage is in the store', () => stored().includes('burst-record-3'));
    expect(stored()).toContain('burst-record-3');

    // Allow reconnect backoff: 500 ms doubling to 15 s, reaching the 4 s step
    // in this outage. Require a restored link before evaluating missing output
    // so a continuing outage cannot be mistaken for silent record loss.
    const shownOrDeclared = (screen: string): boolean =>
      screen.includes('burst-record-3') || gapMarkers(screen) > gapsBefore;
    await phone.until('the link is back after the outage',
      () => phone.connectionTransitions('live') > reconnectsBefore && phone.connectionState() === 'live', 20000);
    await phone.until('the outage turn is on the screen, or the screen says it is missing',
      () => shownOrDeclared(phone.screen()), 15000).catch(() => {});

    // Capture before the next chat publishes on this channel. That publication
    // can trigger gap detection and repair the defect before assertion.
    const afterOutage = phone.screen();

    // After status confirms reconnection, establish liveness by use. Sending
    // during reconnect would be refused as "Not delivered" without later resend.
    phone.typeInto('[data-chat]', 'are you back');
    phone.slide('[data-send]');
    await phone.until('the resident answers over the link', () => phone.screen().includes('echo: are you back'), 20000);

    // Require either displayed records or an explicit missing-history marker.
    // Silence gives the operator no recovery action.
    expect(shownOrDeclared(afterOutage), `the screen read, after the outage: ${afterOutage.slice(-400)}`).toBe(true);
  });
}, 120000);

// An overnight trace of eleven megabytes replayed visibly record by record.
// Opening should show the tail and declare omitted history. Restart the tunnel
// to empty its ring: quiet sessions otherwise opened empty without a gap marker
// after deploy. Post-restart history must come from the control-plane store.
runIf('opening a long conversation shows the end of it, and unfolds the rest on demand', async () => {
  await story('long-conversation', async (stack) => {
    const first = new Phone(stack);
    await first.open();
    const modelId = await stack.startResident('omega');
    await first.until('the session is listed', () => first.$(`[data-model="${modelId}"]`), 10000);
    first.openResident(modelId);
    await first.until('the session screen is open', () => first.$('[data-chat]'));

    await first.untilTakesMessages(modelId);
    first.typeInto('[data-chat]', 'say-a-lot');
    first.slide('[data-send]');
    await first.until('the resident has said all of it',
      () => first.screen().includes('record-600'), 60000);

    // Empty the ring so subsequent history must come from the durable store.
    await stack.restartTunnel();

    // Use a second phone with an empty cache. The first already received the
    // records live and cannot establish replay behavior.
    const second = new Phone(stack);
    await second.open();
    await second.until('the session is listed', () => second.$(`[data-model="${modelId}"]`), 15000);
    second.openResident(modelId);
    await second.until('the end of the conversation is on screen',
      () => second.screen().includes('record-600'), 20000);

    // Opening-tail truncation must omit older records and announce the omission.
    expect(second.screen()).not.toContain('record-450');
    expect(second.screen()).not.toContain('record-001');

    // Check both bounded-page and full-history controls, including their counts.
    const some = second.$('[data-expand-some]');
    const all = second.$('[data-expand-all]');
    expect(some?.textContent).toContain('100');
    expect(all?.textContent).toContain('Load all');
    // Read the first number for either "Load all 512" or "Show 512 earlier".
    const missing = (): number => {
      const text = second.$('[data-expand-all]')?.textContent ?? '';
      const digits = text.match(/\d+/);
      return digits ? Number(digits[0]) : -1;
    };
    const before = missing();
    expect(before).toBeGreaterThan(100);

    // A bounded request must load exactly one hundred records, retain the older
    // gap, and reduce its count by one hundred instead of fetching the full span.
    second.tap('[data-expand-some]');
    await second.until('the previous page of records arrives',
      () => second.screen().includes('record-450'), 30000);
    expect(second.screen()).not.toContain('record-001');
    expect(second.$('.gapmark')).toBeTruthy();
    expect(missing()).toBe(before - 100);

    second.tap('[data-expand-all]');
    // Await gap removal before checking both ends. During backfill, an undersized
    // cache can briefly display the beginning then evict it as later pages arrive.
    // A mid-fetch assertion would pass despite that loss.
    await second.until('nothing is left behind the marker', () => !second.$('.gapmark'), 60000);
    expect(second.screen()).toContain('record-001');
    expect(second.screen()).toContain('record-600');
  });
}, 240000);

/** Read the first number from either marker label, returning -1 without one. */
function missingBehindMarker(p: Phone): number {
  const text = p.$('[data-expand-all]')?.textContent ?? '';
  const digits = text.match(/\d+/);
  return digits ? Number(digits[0]) : -1;
}

// History expansion requires a marker click or an already active fetch.
// On device a reopened session loaded its entire history twice without a tap.
// Replies are keyed by device rather than view, so a delayed response from a
// previous app instance could match a newly announced gap and fetch the rest.
// Inject the reply through `deliverRawFrame` rather than timing a real
// force-close to reproduce that ordering.
runIf('a history reply nobody asked for does not walk the gap', async () => {
  await story('gap-waits', async (stack) => {
    const first = new Phone(stack);
    await first.open();
    const modelId = await stack.startResident('gappy');
    await first.until('the session is listed', () => first.$(`[data-model="${modelId}"]`), 10000);
    first.openResident(modelId);
    await first.until('the session screen is open', () => first.$('[data-chat]'));

    await first.untilTakesMessages(modelId);
    // Exceed the opening tail plus one page to expose both expansion controls.
    first.typeInto('[data-chat]', 'say-a-lot');
    first.slide('[data-send]');
    await first.until('the resident has said all of it',
      () => first.screen().includes('record-600'), 60000);

    // Use an empty-cache phone to exercise truncation rather than records
    // received live by the first phone.
    const phone = new Phone(stack);
    await phone.open();
    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 15000);
    phone.openResident(modelId);
    // Wait for tail content, not only its preceding truncation notice.
    // Injecting into an empty cache lets later tail frames cross the injected
    // cursor and move the marker for an unrelated reason.
    await phone.until('the end of the conversation is on screen',
      () => phone.screen().includes('record-600'), 20000);
    expect(phone.$('[data-expand-some]')).toBeTruthy();
    expect(phone.$('[data-expand-all]')).toBeTruthy();
    expect(phone.screen()).not.toContain('record-001');
    const before = missingBehindMarker(phone);
    expect(before).toBeGreaterThan(100);

    // Inject near the beginning of the missing span, as an interrupted
    // "Load all" would reply. Distinct injected text ensures later assertions
    // identify server records rather than the injected record.
    phone.deliverRawFrame({
      op: 'history',
      channel: `trace/${modelId}`,
      frames: [{
        v: 1, channel: `trace/${modelId}`, model_id: modelId, seq: 5, ts: Date.now(),
        type: 'trace', content_type: 'application/json',
        body: { type: 'assistant', message: { role: 'assistant', content: [{ type: 'text', text: 'a-page-from-a-walk-nobody-started' }] } },
      }],
    });

    // The helper `advanceGap` updates the span and requests the next page
    // synchronously. Check immediately and after the window to distinguish
    // starting a fetch from completing it.
    expect(missingBehindMarker(phone)).toBe(before);

    // Allow enough time for all pages. The positive one-page control below
    // completes well within this window.
    await testWindow(5000, 'a walk nobody asked for would have run every page of the span in this');

    // Without a tap, retain both controls and the original missing count.
    expect(phone.$('[data-expand-some]')).toBeTruthy();
    expect(missingBehindMarker(phone)).toBe(before);
    // Choose a record outside the tail but retained after a full fetch.
    // Absence then establishes no unsolicited load, rather than later eviction.
    expect(phone.screen()).not.toContain('record-100');

    // Verify a real click still fetches one page to exclude a disabled expansion path.
    phone.tap('[data-expand-some]');
    await phone.until('one page of earlier records arrives',
      () => phone.screen().includes('record-450'), 30000);
    expect(phone.screen()).not.toContain('record-001');
    expect(phone.$('.gapmark')).toBeTruthy();
    expect(missingBehindMarker(phone)).toBe(before - 100);
  });
}, 240000);

runIf('a record too large for one frame is readable on the phone', async () => {
  await story('large-record-readable', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await stack.startResident('psi');

    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));

    await phone.untilTakesMessages(modelId);
    phone.typeInto('[data-chat]', 'say-something-enormous');
    phone.slide('[data-send]');

    // Require both content boundaries. Gap disappearance alone can also
    // result from incorrect removal without record delivery.
    await phone.until(
      'the whole of the enormous record is on the screen',
      () => phone.screen().includes('BEGIN-') && phone.screen().includes('-END'),
      30000,
    );
    expect(phone.screen()).not.toContain('too large to send');
  });
}, 120000);

// A real harness process fed two messages emitted two init records with
// the same `session_id`. Rendering each as a start note suggested a restart
// per message. Keep the folder in the header and send two turns to distinguish
// no start announcements from suppressing only the first.
runIf('the session names its folder once, not on every message', async () => {
  await story('no-restart-banner', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await stack.startResident('rho');

    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));

    await phone.until('the header names the folder', () => phone.$('[data-session-context]')?.textContent?.includes('rho'), 15000);

    await phone.untilTakesMessages(modelId);
    for (const text of ['first', 'second']) {
      phone.typeInto('[data-chat]', text);
      phone.slide('[data-send]');
      await phone.until(`the resident answers ${text}`, () => phone.screen().includes(`echo: ${text}`), 15000);
    }
    expect(phone.screen()).not.toContain('session started');
  });
}, 90000);

// jsdom returns zero geometry, so it cannot establish pinned Back positioning.
// Browser checks measure placement. This story verifies that Back still
// leaves the session after a long conversation.
runIf('the way back is still there after a long conversation', async () => {
  await story('back-stays-put', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await stack.startResident('tau');

    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));

    await phone.untilTakesMessages(modelId);
    for (const text of ['one', 'two', 'three', 'four', 'five', 'six']) {
      phone.typeInto('[data-chat]', text);
      phone.slide('[data-send]');
      await phone.until(`the resident answers ${text}`, () => phone.screen().includes(`echo: ${text}`), 15000);
    }

    // Activate Back to detect a control present without a working action.
    phone.tap('[data-back]');
    await phone.until('the session list is back', () => phone.$(`[data-model="${modelId}"] .rowhit`), 10000);
  });
}, 120000);

// Exercise a real blocked harness through card, signed response, tunnel
// verification and control-plane request matching. View tests call handlers
// and target checks measure geometry without establishing that the harness
// receives a decision and resumes.
runIf('a resident blocked on a permission asks the phone, and a tap lets it go', async () => {
  await story('approval-decided', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await stack.startResident('upsilon');

    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));

    await phone.untilTakesMessages(modelId);
    phone.typeInto('[data-chat]', 'ask-permission');
    phone.slide('[data-send]');

    await phone.until('the card reaches the phone',
      () => phone.$('[data-approval="walkthrough-req-1"]'), 20000);
    // Require the command, not merely a tool name, so the requested authority
    // is visible before approval.
    expect(phone.screen()).toContain('the-command-in-question');

    // The fixture emits the request then blocks for stdin. Its absent echo
    // establishes that card arrival has not already resumed the turn.
    expect(phone.screen()).not.toContain('echo: ask-permission');

    phone.tap('[data-approve]');

    // Read the harness report to verify signing, verification, request matching
    // and stdin delivery. This establishes ordinary allow before other stories
    // vary denial, question answers or link interruption.
    await phone.until('the resident was let go',
      () => phone.screen().includes('decision-was-allow'), 20000);

    // Require the interrupted turn to continue, beyond reporting receipt of a decision.
    await phone.until('the turn the question interrupted continues',
      () => phone.screen().includes('echo: ask-permission'), 20000);

    // Record the decision so replay and other devices can distinguish it from
    // a still-pending request.
    await phone.until('the outcome is in the trace',
      () => phone.$('[data-approval-resolved="walkthrough-req-1"]'), 20000);
    expect(phone.$('[data-approval-resolved="walkthrough-req-1"]')?.getAttribute('data-approval-outcome'))
      .toBe('allowed');
    expect(phone.$('[data-approve]')).toBeNull();
  });
}, 90000);

// Require denial at the harness. A decision encoded as allow downstream
// can appear identical on the phone while permitting the command.
runIf('a resident asked about a command the operator will not allow is told so', async () => {
  await story('approval-declined', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await stack.startResident('upsilon');

    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));

    await phone.untilTakesMessages(modelId);
    phone.typeInto('[data-chat]', 'ask-permission');
    phone.slide('[data-send]');

    await phone.until('the card reaches the phone',
      () => phone.$('[data-approval="walkthrough-req-1"]'), 20000);
    expect(phone.screen()).not.toContain('echo: ask-permission');

    phone.tap('[data-decline]');

    // Check the refusal message too. Expiry also uses `deny`, but must report
    // operator absence rather than an explicit refusal, which forbids retry.
    await phone.until('the resident is told it was refused',
      () => phone.screen().includes('decision-was-deny')
        && phone.screen().includes('The operator declined this from the phone'), 20000);
    await phone.until('the turn the question interrupted continues',
      () => phone.screen().includes('echo: ask-permission'), 20000);

    await phone.until('the outcome is in the trace',
      () => phone.$('[data-approval-resolved="walkthrough-req-1"]'), 20000);
    expect(phone.$('[data-approval-resolved="walkthrough-req-1"]')?.getAttribute('data-approval-outcome'))
      .toBe('declined');
    expect(phone.$('[data-decline]')).toBeNull();
    expect(phone.$('[data-approve]')).toBeNull();
  });
}, 90000);

// Claude's permission channel has no answer field. Read the harness report
// to verify the selected answer arrives as the message of a deny response.
runIf('a question from a resident is answered by tapping the option', async () => {
  await story('approval-answered', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await stack.startResident('phi');

    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));

    await phone.untilTakesMessages(modelId);
    phone.typeInto('[data-chat]', 'ask-a-question');
    phone.slide('[data-send]');

    await phone.until('the card reaches the phone',
      () => phone.$('[data-approval="walkthrough-req-2"]'), 20000);
    // Require question options rather than tool-approval controls, which
    // cannot encode an answer.
    expect(phone.screen()).toContain('Do you prefer tabs or spaces?');
    expect(phone.$('[data-option="Tabs"]')).not.toBeNull();
    expect(phone.$('[data-option="Spaces"]')).not.toBeNull();
    expect(phone.$('[data-approve]')).toBeNull();
    expect(phone.screen()).not.toContain('echo: ask-a-question');

    // Send a single-question answer on the option tap without another confirmation.
    phone.tap('[data-option="Spaces"]');

    await phone.until('the resident is told what the operator chose',
      () => phone.screen().includes('approval channel: Spaces'), 20000);
    // Exclude the unselected option so buttons sending identical answers fail.
    expect(phone.screen()).not.toContain('approval channel: Tabs');
    await phone.until('the turn the question interrupted continues',
      () => phone.screen().includes('echo: ask-a-question'), 20000);

    await phone.until('the outcome is in the trace',
      () => phone.$('[data-approval-resolved="walkthrough-req-2"]'), 20000);
    const resolved = phone.$('[data-approval-resolved="walkthrough-req-2"]');
    // Both outcomes encode `deny`, but the transcript must distinguish an
    // answer from refusal.
    expect(resolved?.getAttribute('data-approval-outcome')).toBe('answered');
    expect(resolved?.textContent).toContain('Spaces');
    expect(phone.$('[data-option="Spaces"]')).toBeNull();
  });
}, 90000);

/** Mirror `ANSWER_PREFIX` from `approval.rs`. Answers travel as deny-message
 * text, so the prefix distinguishes them from an explicit refusal. */
const ANSWER_PREFIX = '[tunel] The operator answered from the remote app approval channel: ';

/** Mirror `NOTE_PREFIX` from `approval.rs` without its leading separator
 * newline, which rendering may omit. The channel carries one string, so
 * the label distinguishes a card-level note from the selected answers.
 * Checking note text alone would accept an unlabeled note as an answer. */
const NOTE_PREFIX = '[tunel] The operator also left a note about the whole request, '
  + 'which is not an answer to any single question: ';

/** Read `decision-was-<behavior> | <message>` from the fixture's report of
 * stdin. Phone state and daemon records can be correct while the final
 * harness write is wrong. Retain following screen text because assertions
 * locate the answer and note using distinct prefixes. */
function decisionHandedToHarness(phone: Phone): string | null {
  const screen = phone.screen();
  const at = screen.indexOf('decision-was-');
  return at < 0 ? null : screen.slice(at);
}

// A multi-question card needs one card-level note box. Joined replies carry
// no question identity for free text, so per-question fields could misassign it.
// Check the complete harness report: an unlabeled note can be mistaken for
// an answer, while a note inside the comma-separated reply can split into
// question choices. Include a comma to detect that second failure.
runIf('a note on a card that asks three things reaches the harness as a note, not as an answer', async () => {
  await story('approval-note-box', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await stack.startResident('nu');

    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));

    await phone.untilTakesMessages(modelId);
    phone.typeInto('[data-chat]', 'ask-three-questions');
    phone.slide('[data-send]');

    await phone.until('the card reaches the phone',
      () => phone.$('[data-approval="walkthrough-req-6"]'), 20000);
    const card = '[data-approval="walkthrough-req-6"]';

    // Establish the multi-question condition for one card-level note box.
    // A single-question card uses a different input path.
    expect(phone.all(`${card} .approval-ask`)).toHaveLength(3);
    await phone.until('the card offers one box for the card as a whole',
      () => phone.$(`${card} input[data-answer-note]`), 15000);
    expect(phone.all(`${card} input[data-answer-note]`)).toHaveLength(1);
    // Option-bearing questions must not acquire per-question text fields.
    expect(phone.all(`${card} input[data-answer-text]`)).toHaveLength(0);
    // The fixture remains blocked on stdin until the decision arrives.
    expect(phone.screen()).not.toContain('echo: ask-three-questions');

    // Leave one question unanswered to detect unwanted labels in the joined reply.
    phone.tap(`${card} [data-option-key="0:Postgres"]`);
    phone.tap(`${card} [data-option-key="1:Later"]`);

    // The adapter splits joined replies at `", "`. Keep the note out of that
    // reply so punctuation cannot become unintended option fragments.
    const NOTE = 'after the freeze, and tell me before you run the migration';
    phone.typeInto(`${card} input[data-answer-note]`, NOTE);
    phone.tap(`${card} [data-answer]`);

    await phone.until('the harness was told what the operator decided',
      () => decisionHandedToHarness(phone), 25000);
    // Await note text separately from the first decision output so a partial
    // render cannot be mistaken for a decision delivered without its note.
    await phone.until('the note reached the harness',
      () => decisionHandedToHarness(phone)?.includes(NOTE), 25000);
    const handed = decisionHandedToHarness(phone)!;

    // Both use `deny`, so require answer text without the explicit refusal message.
    expect(handed.startsWith('decision-was-deny')).toBe(true);
    expect(handed).not.toContain('The operator declined this from the phone');

    // Preserve selected option order and keep the note under its distinct label.
    expect(handed).toContain(`${ANSWER_PREFIX}Postgres, Later`);
    expect(handed).toContain(`${NOTE_PREFIX}${NOTE}`);

    // Inspect the span between answer and note prefixes. It must contain
    // only selected labels, excluding an unlabeled or reply-embedded note.
    const answered = handed.slice(
      handed.indexOf(ANSWER_PREFIX) + ANSWER_PREFIX.length,
      handed.indexOf(NOTE_PREFIX),
    );
    expect(answered.trim()).toBe('Postgres, Later');
    // Exclude the note as an answer in its own right.
    expect(handed).not.toContain(`${ANSWER_PREFIX}${NOTE}`);
    // Check the reply span for the short label `On`, which could otherwise
    // match unrelated words elsewhere in the screen.
    expect(answered).not.toContain('On');
    expect(answered).not.toContain('SQLite');

    // Require continuation of the interrupted turn after the answer.
    await phone.until('the turn the question interrupted continues',
      () => phone.screen().includes('echo: ask-three-questions'), 20000);

    // The transcript must report `answered` even though the transport uses `deny`.
    await phone.until('the outcome is in the trace',
      () => phone.$('[data-approval-resolved="walkthrough-req-6"]'), 20000);
    expect(phone.$('[data-approval-resolved="walkthrough-req-6"]')
      ?.getAttribute('data-approval-outcome')).toBe('answered');
    expect(phone.$(`${card} [data-answer]`)).toBeNull();
  });
}, 90000);

// A map-triggered rebuild removed a question button between touch and click
// on a phone. Require the app to retain frame-object identity across unrelated
// control updates so the view skips rebuilding. jsdom cannot inject a map
// mid-gesture or exercise pointer capture, so check node identity and then
// activate the retained node to establish that its action still works.
runIf('an activity map arriving under an open card does not take the answer with it', async () => {
  await story('approval-survives-activity-map', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await stack.startResident('xi');

    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));

    await phone.untilTakesMessages(modelId);
    phone.typeInto('[data-chat]', 'ask-a-question');
    phone.slide('[data-send]');

    await phone.until('the card reaches the phone',
      () => phone.$('[data-approval="walkthrough-req-2"]'), 20000);
    const before = phone.$('[data-option="Spaces"]');
    expect(before).not.toBeNull();

    // Inject a valid map because the daemon publishes only changes and a
    // blocked resident need not change. Use the next control sequence to
    // avoid creating a gap in the real connection.
    phone.deliverRawFrame({
      op: 'frame',
      frame: {
        v: 1, channel: 'control', seq: phone.nextSeq('control'), ts: Date.now(),
        type: 'models', content_type: 'application/json',
        body: { models: [{ id: modelId, state: 'running', last_activity: Date.now(), pending_approvals: 1 }] },
      },
    });
    // Await the coalesced animation frame. An immediate identity check
    // could pass before the redraw runs.
    await nextAnimationFrame();

    expect(phone.$('[data-option="Spaces"]')).toBe(before);

    phone.tap('[data-option="Spaces"]');
    await phone.until('the resident is told what the operator chose',
      () => phone.screen().includes('approval channel: Spaces'), 20000);
  });
}, 90000);

// Show the pending request count immediately on arrival. Without it, a
// session blocked on an operator appears indistinguishable from one thinking.
runIf('a session waiting on the operator says so from the list', async () => {
  await story('approval-on-the-list', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await stack.startResident('chi');

    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));

    await phone.untilTakesMessages(modelId);
    phone.typeInto('[data-chat]', 'ask-permission');
    phone.slide('[data-send]');
    await phone.until('the card reaches the phone',
      () => phone.$('[data-approval="walkthrough-req-1"]'), 20000);

    phone.tap('[data-back]');
    await phone.until(
      'the row says this session is waiting on its operator',
      () => phone.$(`[data-model="${modelId}"][data-pending-approvals="1"]`),
      20000,
    );
    // Require visible waiting text, not only an attribute unreadable by the operator.
    expect(phone.$(`[data-model="${modelId}"]`)?.textContent).toContain('waiting for you');

    // After answering, clear the waiting count. A badge that never clears
    // would falsely label every session that has asked a question.
    phone.openResident(modelId);
    await phone.until('the session screen is open again', () => phone.$('[data-approve]'), 20000);
    phone.tap('[data-approve]');
    await phone.until('the resident was let go',
      () => phone.screen().includes('decision-was-allow'), 20000);

    phone.tap('[data-back]');
    await phone.until(
      'the row stops saying the session is waiting',
      () => phone.$(`[data-model="${modelId}"]`) && !phone.$(`[data-model="${modelId}"][data-pending-approvals]`),
      20000,
    );
    expect(phone.$(`[data-model="${modelId}"]`)?.textContent).not.toContain('waiting for you');
  });
}, 90000);

// Replay a request created during outage without an outcome. Separate
// request and resolution records let another device or a restarted app
// reconstruct that the question remains answerable.
runIf('a question asked while the phone was away is there, and answerable, when it comes back', async () => {
  await story('approval-replayed', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await stack.startResident('psi');

    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));

    await phone.untilTakesMessages(modelId);
    // Delay the fixture request by one second so it is created during the
    // outage, rather than racing close and arriving live.
    phone.typeInto('[data-chat]', 'ask-in-a-moment');
    phone.slide('[data-send]');
    await phone.until(
      'the message has reached the resident',
      () => phone.$('.tline.is-user:not(.is-undelivered)'),
      15000,
    );
    await phone.holdLinkDown(3000);

    // Read before another event-loop turn after outage ends, before any
    // reconnected frame can be processed.
    expect(phone.$('[data-approval="walkthrough-req-1"]')).toBeNull();

    await phone.until('the card arrives once the link is back',
      () => phone.$('[data-approval="walkthrough-req-1"]'), 30000);
    expect(phone.screen()).toContain('the-command-in-question');
    // The outage must not answer or expire the request and resume the resident.
    expect(phone.screen()).not.toContain('echo: ask-in-a-moment');

    // Activate the replayed card: rendering alone would miss an unusable answer control.
    phone.tap('[data-approve]');
    await phone.until('the resident was let go',
      () => phone.screen().includes('decision-was-allow'), 20000);
    await phone.until('the turn the question interrupted continues',
      () => phone.screen().includes('echo: ask-in-a-moment'), 20000);
    await phone.until('the outcome is in the trace',
      () => phone.$('[data-approval-resolved="walkthrough-req-1"]'), 20000);
  });
}, 120000);

// Exercise `unknown_control_request` from the real shim through store and
// renderer, rather than testing only a hand-built record. Harness startup
// failure, spool overflow and refusal of the permission flag need different
// fixture setup. This path can produce a real unsupported request and must
// show readable failure text while allowing the harness turn to continue.
runIf('a request nothing could answer reads as words, not as a line of JSON', async () => {
  await story('shim-failure-has-words', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await stack.startResident('chi');

    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));

    await phone.untilTakesMessages(modelId);
    phone.typeInto('[data-chat]', 'ask-something-strange');
    phone.slide('[data-send]');

    await phone.until('the trace carries the failure',
      () => phone.$('[data-failure="unknown_control_request"]'), 20000);

    // Check readable content independently of `data-failure`, which could
    // be present on an otherwise empty row.
    const row = phone.$('[data-failure="unknown_control_request"]')!;
    expect(row.textContent).toContain('NOT UNDERSTOOD');
    expect(row.textContent).toContain(
      'The harness asked for something tunel can’t answer.',
    );
    // Preserve this occurrence's detail in addition to the generic sentence.
    expect(row.querySelector('[data-failure-reason]')?.textContent)
      .toContain('does not understand');
    // Keep adapter failure distinct from lifecycle events recorded by the
    // control plane. It does not establish a session state transition.
    expect(row.getAttribute('data-lifecycle')).toBeNull();
    expect(phone.screen()).not.toContain('"subtype":"unknown_control_request"');

    // The shim must answer unsupported requests as well as record them,
    // so the harness does not remain blocked.
    await phone.until('the turn goes on',
      () => phone.screen().includes('echo: ask-something-strange'), 20000);
  });
}, 120000);

// On iOS, leaving touch routing entirely to the engine can consume the first
// tap after keyboard closure. Verify the real app registers an empty passive
// capture listener. jsdom has no keyboard or gesture arbitration, so tapping
// here cannot establish the effect of registration.
runIf('the app registers a touch listener, so the engine routes taps to the page', async () => {
  await story('touch-routing', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();

    const touch = phone.listenersOnDocument().filter((l) => l.type === 'touchstart');
    expect(touch.length).toBeGreaterThan(0);
    expect(touch.some((l) => {
      const o = l.options as AddEventListenerOptions | undefined;
      return o?.passive === true && o?.capture === true;
    })).toBe(true);
  });
}, 60000);

runIf('a story leaves no socket behind it', async () => {
  await story('no-socket-leak', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    // The gear establishes that the app rendered, independently of build-ID text.
    await phone.until('the app is connected', () => phone.$('[data-open-settings]'), 10000);

    const before = phone.openSocketCount();
    phone.dispose();

    // A second disposal must not throw or restart reconnect attempts.
    phone.dispose();
    await testWindow(1500, 'a reconnect on the backoff would have opened a socket in this');

    expect(before).toBeGreaterThan(0);
    expect(phone.openSocketCount()).toBe(0);
  });
}, 60000);

// ---------------------------------------------------------------------------
// Inject malformed commands that ordinary app senders cannot compose.
// These cases detect server actions on silently defaulted missing fields.
// Use a separately enrolled device for signed encrypted frames while the
// phone observes. Use `phone.asThisDevice()` only for sender-keyed state
// such as notification settings. Keep the app build unchanged so the server
// is tested against independently supplied bytes.

/** Pair a separate device, then resume another `Conn` with its keys and
 * subscribe to control receipts. Pairing alone installs a callback that
 * reads only `paired` or `error`, not ongoing request acknowledgements. */
async function secondDevice(stack: Stack): Promise<{
  keys: DeviceKeys;
  conn: Conn;
  events: ConnEvent[];
  /** Send the supplied body unchanged because the app senders construct
   * valid bodies and cannot express these malformed inputs. */
  sendFrame(frame: Frame): void;
  dispose(): void;
}> {
  const keys = generateDeviceKeys();
  const bundle = {
    token: stack.token(),
    server_pub_hex: stack.serverPubHex,
    ws_url: stack.wsUrl,
    wg_endpoint: '',
    wg_subnet_base: '10.7.0',
  };
  const pairConn = new Conn({ keys, cache: new TraceCache(4), connect: () => wsTransport(stack.wsUrl) });
  const state = await pairConn.pair(bundle);
  pairConn.dispose();

  const conn = new Conn({ keys, cache: new TraceCache(64), connect: () => wsTransport(stack.wsUrl) });
  const events: ConnEvent[] = [];
  conn.on((e) => events.push(e));
  await conn.resume(state);
  conn.subscribe('control', 'live');
  return {
    keys,
    conn,
    events,
    sendFrame(frame: Frame): void {
      (conn as unknown as { txSend(m: { op: 'send_frame'; frame: Frame }): void })
        .txSend({ op: 'send_frame', frame });
    },
    dispose(): void { conn.dispose(); },
  };
}

/** Latch banner appearance with a mutation observer. A later valid snapshot
 * clears frame errors, so polling under load can miss a banner that rendered.
 * Observe attributes too because the selector identifies the banner by one. */
function latchPresence(phone: Phone, selector: string): { seen: boolean; stop(): void } {
  const state = { seen: false, stop: (): void => watcher.disconnect() };
  const read = (): void => { if (phone.$(selector)) state.seen = true; };
  const watcher = new MutationObserver(read);
  // Read initial state because no mutation announces an already present banner.
  read();
  watcher.observe(phone.root, { subtree: true, childList: true, attributes: true });
  return state;
}

// Require the signed stop payload to name its target. Falling back to the
// unsigned envelope allowed a signed targetless request to stop any named
// resident. The helper `Conn.sendStop` fills both fields, so inject this
// malformed shape directly. Check a visible refusal too: silently dropping
// the command would preserve the registry but leave the operator waiting.
runIf('a stop whose target was never signed for is refused, and the session says so', async () => {
  await story('stop-without-a-target', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await stack.startResident('alpha');
    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));

    await phone.untilTakesMessages(modelId);
    // Seed a conversation so the refusal is inserted among existing content.
    phone.typeInto('[data-chat]', 'still there');
    phone.slide('[data-send]');
    await phone.until('the resident answers', () => phone.screen().includes('echo: still there'), 15000);

    const other = await secondDevice(stack);
    try {
      // Sign a targetless payload while naming the resident only in the
      // unsigned envelope. That field must not supply the command target.
      other.sendFrame({
        v: PROTO_V, channel: 'control', model_id: modelId, seq: 0, ts: Date.now(),
        type: 'stop', content_type: 'application/json',
        body: signedBody(other.keys, { action: 'stop', mode: 'stop', nonce: 'targetless-stop' }),
      });

      await phone.until(
        'the trace says a command was refused',
        () => phone.$('[data-lifecycle="refused"]'),
        25000,
      );

      // Render refusal as a lifecycle rule, not conversational speech. Compose
      // its sentence from the command and reason enum values, not sender text.
      const mark = phone.$('[data-lifecycle="refused"]')!;
      expect(mark.className).toContain('lifemark');
      expect(mark.querySelector('.rule')).not.toBeNull();
      expect(mark.querySelector('.tbubble')).toBeNull();
      expect(mark.textContent).toContain('REFUSED');
      expect(mark.textContent).toContain('Stop');
      expect(mark.textContent).toContain('something it needs was missing');

      // Check the authoritative registry and a fresh reply. Screen state alone
      // could remain `running` on a stale activity snapshot after an actual kill.
      expect(stack.registryState(modelId)).toBe('running');
      expect(phone.$('[data-lifecycle="stopped"]')).toBeNull();
      phone.typeInto('[data-chat]', 'are you still working');
      phone.slide('[data-send]');
      await phone.until(
        'the resident is still there to answer',
        () => phone.screen().includes('echo: are you still working'),
        15000,
      );
    } finally {
      other.dispose();
    }
  });
}, 120000);

// Blank answers must return `invalid`, retain answer controls and send
// nothing to the harness. Converting whitespace to decline would record
// a decision the operator never made and incorrectly tell the model no.
runIf('a blank answer to a question decides nothing, and leaves the card waiting', async () => {
  await story('blank-answer', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await stack.startResident('phi');
    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));

    await phone.untilTakesMessages(modelId);
    phone.typeInto('[data-chat]', 'ask-a-question');
    phone.slide('[data-send]');
    await phone.until('the card reaches the phone',
      () => phone.$('[data-approval="walkthrough-req-2"]'), 20000);
    expect(phone.$('[data-option="Spaces"]')).not.toBeNull();

    const other = await secondDevice(stack);
    try {
      // The view guards blank answers, but `Conn.sendApproval` sends supplied
      // whitespace unchanged. Use a real enrolment to exercise the server guard
      // for a client without the view check.
      other.conn.sendApproval(modelId, 'walkthrough-req-2', { decision: 'answer', reply: '   ' });

      // Require `invalid`. A `resolved` receipt could remove controls for
      // a question nobody answered.
      await until(
        'the server answers the blank reply',
        () => other.events.find(
          (e) => e.kind === 'approval' && e.state === 'acknowledged',
        ) as Extract<ConnEvent, { kind: 'approval' }> | undefined,
        20000,
      ).then((e) => expect(e.result).toBe('invalid'));

      // The fixture blocks in `await_decision` and reports every response.
      // Require no decision report, answer or continuation before a valid response.
      expect(phone.screen()).not.toContain('decision-was-');
      expect(phone.screen()).not.toContain('approval channel:');
      expect(phone.screen()).not.toContain('echo: ask-a-question');
      // No resolution record may imply that the blank reply settled the request.
      expect(phone.$('[data-approval-resolved="walkthrough-req-2"]')).toBeNull();

      // Answer through the retained card to exclude a card that remains
      // visible but whose request is no longer active.
      phone.tap('[data-option="Spaces"]');
      await phone.until('the resident is told what the operator chose',
        () => phone.screen().includes('approval channel: Spaces'), 20000);
      await phone.until('the turn the question interrupted continues',
        () => phone.screen().includes('echo: ask-a-question'), 20000);
      await phone.until('the outcome is in the trace',
        () => phone.$('[data-approval-resolved="walkthrough-req-2"]'), 20000);
      expect(phone.$('[data-approval-resolved="walkthrough-req-2"]')
        ?.getAttribute('data-approval-outcome')).toBe('answered');
    } finally {
      other.dispose();
    }
  });
}, 120000);

// Malformed notification values such as `"true"` or `1` were defaulted to
// false, disabling persisted alerts without explanation. Send as this device:
// the daemon derives device identity from Noise rather than the unsigned body,
// so another enrolment would change another device's notification settings.
runIf('a malformed notify is refused, and the bell does not move', async () => {
  const diagnostic = vi.spyOn(console, 'error').mockImplementation(() => {});
  try {
    await story('malformed-notify', async (stack) => {
      const phone = new Phone(stack);
      await phone.open();
      const modelId = await stack.startResident('iota');
      await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);

      const bell = (): string | null | undefined =>
        phone.$(`[data-model="${modelId}"] [data-bell]`)?.getAttribute('data-bell');
      expect(bell()).toBe('off');

      // Establish a valid enabled state through `notify_state` before testing
      // that malformed requests preserve it.
      phone.tap(`[data-model="${modelId}"] [data-bell]`);
      await phone.until('the server confirms the session may wake this phone',
        () => bell() === 'on', 10000);

      const said = latchPresence(phone, '[data-frame-error]');
      try {
        // Both values produce `None` from `as_bool()` and must not default to false.
        for (const on of ['true', 1]) {
          phone.asThisDevice((conn) => conn.sendNotify(modelId, on as unknown as boolean));
        }

        // Require visible refusal. The generic banner does not identify alerts,
        // but silently discarding malformed input would hide the original defect.
        await until('the app says the server refused something', () => said.seen, 15000);

        // Require two durable refusal marks for two malformed requests. Checking
        // only one would allow the second request to be silently accepted.
        phone.openResident(modelId);
        await phone.until('the session screen is open', () => phone.$('[data-chat]'));
        await phone.until(
          'both refusals are in the trace',
          () => phone.all('[data-lifecycle="refused"]').length >= 2,
          25000,
        );
        await phone.until('both refusal diagnostics arrive', () => diagnostic.mock.calls.length === 2);
        const mark = phone.$('[data-lifecycle="refused"]')!;
        expect(mark.textContent).toContain('Alerts');
        expect(mark.textContent).toContain('a value was of the wrong kind');

        // Return to the original screen and verify the bell retains enabled state.
        phone.tap('[data-back]');
        await phone.until('the list is back', () => phone.$(`[data-model="${modelId}"]`), 10000);
        expect(bell()).toBe('on');

        // A valid request must still toggle state, excluding refusal that
        // leaves the notification control unusable.
        phone.tap(`[data-model="${modelId}"] [data-bell]`);
        await phone.until('the server confirms it may not', () => bell() === 'off', 10000);
      } finally {
        said.stop();
      }
    });
    expect(diagnostic.mock.calls).toEqual([["a notify's `on` must be true or false"], ["a notify's `on` must be true or false"]]);
  } finally {
    diagnostic.mockRestore();
  }
}, 120000);

// Reject version 1 and missing-version greetings after the Noise handshake,
// report both client and server versions, then close the socket. Accept only
// the current schema to avoid alternate parsing paths at the control boundary.
//
// Substitute only the greeting. Keep the real app connection, handshake and
// enrolment paths rather than changing the app build.
//
// Check connection events rather than screen text here. Pairing propagates
// the refusal verbatim, but resumed `ServerMsg::Error` uses a generic banner
// without version or recovery instructions.
runIf('a client speaking the old schema is refused, and told which versions', async () => {
  await story('old-schema-client', async (stack) => {
    // Establish current-client success so stale-client refusal cannot be
    // attributed to a generally broken server.
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await stack.startResident('alpha');
    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);

    const bundle = (token: string) => ({
      token,
      server_pub_hex: stack.serverPubHex,
      ws_url: stack.wsUrl,
      wg_endpoint: '',
      wg_subnet_base: '10.7.0',
    });

    // A missing-version greeting reproduces an app predating the version
    // field. The pairing path propagates `Conn.pair`'s error unchanged.
    const staleToken = stack.token();
    const stalePair = new Conn({
      keys: generateDeviceKeys(), cache: new TraceCache(4),
      connect: () => staleGreeting(stack.wsUrl, JSON.stringify({ op: 'pair' })),
    });
    let refusal = '';
    try {
      await stalePair.pair(bundle(staleToken));
    } catch (e) {
      refusal = (e as Error).message;
    } finally {
      stalePair.dispose();
    }
    // Require both versions to distinguish stale client from stale deployment,
    // and the recovery instruction needed to reconnect.
    expect(refusal).toContain('This app is out of date');
    expect(refusal).toContain('Force-close it and open it again');
    expect(refusal).toContain(`server v${PROTO_V}`);
    expect(refusal).toContain('this app v1');

    // Version rejection must precede token redemption so the invitation
    // remains usable by a current client.
    const current = new Conn({
      keys: generateDeviceKeys(), cache: new TraceCache(4),
      connect: () => wsTransport(stack.wsUrl),
    });
    const paired = await current.pair(bundle(staleToken));
    expect(paired.deviceId.length).toBeGreaterThan(0);
    current.dispose();

    // Enrol with the current schema, then resume with the old greeting.
    const keys = generateDeviceKeys();
    const enrol = new Conn({ keys, cache: new TraceCache(4), connect: () => wsTransport(stack.wsUrl) });
    const state = await enrol.pair(bundle(stack.token()));
    enrol.dispose();

    const stale = new Conn({
      keys, cache: new TraceCache(4),
      connect: () => staleGreeting(stack.wsUrl, JSON.stringify({ op: 'resume', v: 1 })),
    });
    const seen: ConnEvent[] = [];
    stale.on((e) => seen.push(e));
    try {
      // Complete Noise before emitting the encrypted refusal, avoiding a
      // pre-handshake version oracle. Resume resolves before that error arrives.
      await stale.resume(state);
      const told = await until(
        'the server refuses the stale client in words',
        () => seen.find((e) => e.kind === 'error') as Extract<ConnEvent, { kind: 'error' }> | undefined,
        15000,
      );
      expect(told.message).toContain('This app is out of date');
      expect(told.message).toContain(`server v${PROTO_V}`);
      expect(told.message).toContain('this app v1');
      // Close the refused connection so the app enters reconnect backoff
      // instead of retaining a socket the server will no longer answer.
      await until(
        'the connection is closed on it',
        () => seen.some((e) => e.kind === 'status' && e.state === 'reconnecting'),
        15000,
      );
    } finally {
      stale.dispose();
    }

    // Malformed-client probes must not disrupt the current phone connection.
    expect(phone.$(`[data-model="${modelId}"]`)).not.toBeNull();
  });
}, 120000);

/** Replace only the first text send, the greeting. Subsequent frames are
 * binary and retain the real connection implementation. Keep stale input
 * in this transport wrapper rather than changing `wire.ts`, preserving an
 * independent test of the server's input boundary. */
function staleGreeting(url: string, greeting: string): Transport {
  const t = wsTransport(url);
  let greeted = false;
  return {
    send(d: Uint8Array | string): void {
      if (!greeted && typeof d === 'string') { greeted = true; t.send(greeting); return; }
      t.send(d);
    },
    onBinary: (cb) => t.onBinary(cb),
    onText: (cb) => t.onText(cb),
    onClose: (cb) => t.onClose(cb),
    close: () => t.close(),
  };
}

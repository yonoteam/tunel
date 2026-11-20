// @vitest-environment jsdom
//
// The walkthrough, continued: the second half of the stories that were one
// file, `stories.test.ts`, whose header says what a walkthrough story is and
// why one is allowed to be slow. Split so vitest runs the two halves in
// parallel — inside one file the stories run one after another.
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

/** Resolves after the next animation frame has run. The app coalesces every
 *  redraw onto one (`render-schedule.ts`), and a redraw asked for before this
 *  is called runs ahead of it — so this is the moment a screen read is
 *  evidence of what that redraw drew. */
function nextAnimationFrame(): Promise<void> {
  return new Promise((resolve) => { requestAnimationFrame(() => resolve()); });
}

/** Mirrors `STARTUP_DEADLINE_MS` in `crates/tunel-cp/src/daemon/mod.rs`: a row
 *  that reads Starting leaves it, at the latest, by that deadline. */
const STARTUP_DEADLINE_MS = 60_000;

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));
runIf('a resident whose death cannot be confirmed offers a stop, not a pick up', async () => {
  await story('unreachable-offers-stop', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await stack.startResident('iota');
    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);

    // Stranded only once the row positively reads running. From Starting a
    // lost shim moves nothing until the startup deadline, and a launch record
    // written after the spawn makes the shim's first dial refused once and
    // redialled, so a listed row can still read Starting.
    await phone.until(
      'the row reads running',
      () => phone.$(`[data-model="${modelId}"] [data-state="running"]`),
      STARTUP_DEADLINE_MS,
    );

    // The shim ends with nothing left to say whether the resident went with
    // it, which is what an out-of-band kill leaves behind when the launcher
    // cannot answer for the unit afterwards. Not a stop: nothing confirmed
    // this resident is down, and a state that says otherwise would authorize
    // a pick-up onto a transcript something may still be writing.
    stack.strandResident(modelId);
    await phone.until(
      'the row says the resident cannot be confirmed down',
      () => phone.$(`[data-model="${modelId}"] [data-state="unreachable"]`),
      30000,
    );
    expect(stack.registryState(modelId)).toBe('unreachable');

    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));
    // Exactly one way out, and it is the one that matches the state: a stop,
    // because a stop is what settles a death nobody could confirm. Both
    // controls would be a choice with no right answer, and neither would be a
    // session with no way out of the state at all.
    expect(phone.$('[data-stop]')).not.toBeNull();
    expect(phone.$('[data-pick-up]')).toBeNull();

    // Slid, not merely present. The one control on offer has to be the exit
    // from the state, or it is decoration on a dead end.
    phone.slide('[data-stop]');
    await phone.until(
      'the server answers the stop',
      () => phone.$('[data-stop-result="not-found"]'),
      25000,
    );
    expect(phone.screen()).toContain('Nothing was running to stop');
    // Settled on the server, which is what makes the session pickable again —
    // and the screen now offers that instead.
    await phone.until('the settled session offers to be picked up', () => phone.$('[data-pick-up]'), 20000);
    expect(phone.$('[data-stop]')).toBeNull();
    expect(stack.registryState(modelId)).toBe('stopped');
  });
}, 120000);

/** How long the slow-start story holds the fake harness silent before its
 *  first line. Far longer than the phone takes to list, open and send, so a
 *  story that does not wait for the resident loses the race every time rather
 *  than only on a loaded machine. */
const SLOW_START_MS = 3000;

/** The walkthrough's own wait for a freshly started resident, pinned.
 *
 *  A resident that has not connected yet refuses a chat ("session not
 *  connected"), and nothing queues it. Stories used to send as soon as the row
 *  was listed and lost that race whenever residents started slowly, a
 *  different handful each run. Here the harness is held silent on purpose, so
 *  without `untilTakesMessages` the send is refused every time. */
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

/** A turn spoken into an outage, on the screen it was spoken to.
 *
 *  The shape of a loss the operator saw on the device: a resident working
 *  through a turn while the cellular link flaps, and a trace that simply stops
 *  mid-turn — no marker, no error, and nothing in the control plane's log,
 *  because the control plane published every record correctly and never knew
 *  the phone was gone.
 *
 *  Two assertions, in the order that tells the two failures apart. The store is
 *  read first: records that never reached the disk are a different defect from
 *  records that reached it and never reached the phone, and every fix differs
 *  on which it is. Only then is the screen asked.
 *
 *  The session is deliberately never left and reopened. Reopening subscribes
 *  from zero and repaints the whole trace from the store, which heals the
 *  screen and would hide exactly what this is about. */
runIf('a turn spoken while the link is away is not lost in silence', async () => {
  await story('records-while-away', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await stack.startResident('omega');

    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));

    await phone.untilTakesMessages(modelId);
    // The ask goes down the link that is about to be taken, and the resident
    // waits a second before answering — so the whole of its turn is produced
    // while this phone is gone, rather than racing the close.
    phone.typeInto('[data-chat]', 'speak-in-a-moment');
    phone.slide('[data-send]');
    // The link cannot be taken until the ask has actually gone down it —
    // closing the socket in the same tick as the send discards the send, and
    // the story then proves nothing about a resident that never spoke. The
    // user's own line reaching the trace is the control plane saying it
    // delivered the message, which is the earliest honest moment to drop.
    await phone.until(
      'the message has reached the resident',
      () => phone.$('.tline.is-user:not(.is-undelivered)'),
      15000,
    );
    // What the screen already declared before the outage does not count as
    // declaring what the outage left out. The opening tail can land after the
    // user's own line, which then draws "Show N earlier" for the history the
    // tail is still bringing — a marker about the past, not the outage.
    const gapMarkers = (screen: string): number => (screen.match(/Show \d+ earlier/g) ?? []).length;
    const gapsBefore = gapMarkers(phone.screen());
    const reconnectsBefore = phone.connectionTransitions('live');
    await phone.holdLinkDown(4000);

    // The store first, so a turn that never reached the disk is not reported
    // as a turn the phone failed to show.
    const traceFile = path.join(stack.dir, 'traces', `trace%2F${modelId}.jsonl`);
    const stored = (): string => (existsSync(traceFile) ? readFileSync(traceFile, 'utf8') : '');
    await until('the turn spoken into the outage is in the store', () => stored().includes('burst-record-3'));
    expect(stored()).toContain('burst-record-3');

    // Then the screen, for as long as the app's own backoff takes to bring the
    // link back: 500 ms doubling to a 15 s cap, and the outage above only
    // reaches the 4 s step. Silence never satisfies this, so a defect runs it
    // to its bound and is reported by the assertion below — after the
    // liveness proof, which is what tells silence from an outage that never
    // ended.
    const shownOrDeclared = (screen: string): boolean =>
      screen.includes('burst-record-3') || gapMarkers(screen) > gapsBefore;
    // The link back first, by the app's own account: what the screen reads
    // before that is about an outage still in progress.
    await phone.until('the link is back after the outage',
      () => phone.connectionTransitions('live') > reconnectsBefore && phone.connectionState() === 'live', 20000);
    await phone.until('the outage turn is on the screen, or the screen says it is missing',
      () => shownOrDeclared(phone.screen()), 15000).catch(() => {});

    // Captured before anything that could heal it. The liveness proof below
    // publishes a frame on this very channel, which is what wakes the app's
    // gap detection — read the screen after that and the defect repairs itself
    // under the assertion.
    const afterOutage = phone.screen();

    // The link is live — known from the app's own status above, and proven
    // here by use. A message slid before the link was back is refused "Not
    // delivered" by design and never sent later, which is what this story
    // once did under load.
    phone.typeInto('[data-chat]', 'are you back');
    phone.slide('[data-send]');
    await phone.until('the resident answers over the link', () => phone.screen().includes('echo: are you back'), 20000);

    // Either the records are on the screen or the screen says they are
    // missing. Silence is the defect: there is no third answer a person could
    // act on.
    expect(shownOrDeclared(afterOutage), `the screen read, after the outage: ${afterOutage.slice(-400)}`).toBe(true);
  });
}, 120000);

// Opening a session that had run overnight replayed every record it held,
// visibly, one after another — one such trace was eleven megabytes. What the
// phone wants is the end of the conversation, and what it must never be given
// is a shortened history that says nothing about being short.
//
// The tunnel is restarted in the middle of this, which is what every deploy
// does and what the defect on the device needed: with the in-memory ring gone,
// a session that had gone quiet opened to nothing at all — no records, and no
// marker to say any were missing. Only the store still holds the conversation
// at that point, so everything below the restart is an assertion about a reply
// read off disk.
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

    // The ring goes. Everything the phone is shown from here on has to come
    // out of the control plane's store, because there is nowhere else left
    // that it could come from.
    await stack.restartTunnel();

    // A second phone, which is what a fresh open actually is: its own cache,
    // holding none of this. The first phone's screen proves nothing here — it
    // watched every record arrive live.
    const second = new Phone(stack);
    await second.open();
    await second.until('the session is listed', () => second.$(`[data-model="${modelId}"]`), 15000);
    second.openResident(modelId);
    await second.until('the end of the conversation is on screen',
      () => second.screen().includes('record-600'), 20000);

    // The end, not the beginning — and the beginning is accounted for rather
    // than missing, which is the difference between this and losing records.
    expect(second.screen()).not.toContain('record-450');
    expect(second.screen()).not.toContain('record-001');

    // Two things a reader can want, and the marker offers both. The counts are
    // read off the controls rather than assumed: what one tap brings, and how
    // many there are.
    const some = second.$('[data-expand-some]');
    const all = second.$('[data-expand-all]');
    expect(some?.textContent).toContain('100');
    expect(all?.textContent).toContain('Load all');
    // "Load all 512" and "Show 512 earlier" both carry one
    // number, read from the first digit on the control, so one reader serves
    // the marker in either shape.
    const missing = (): number => {
      const text = second.$('[data-expand-all]')?.textContent ?? '';
      const digits = text.match(/\d+/);
      return digits ? Number(digits[0]) : -1;
    };
    const before = missing();
    expect(before).toBeGreaterThan(100);

    // A page, and only a page. It brings records that were not on the screen,
    // it does not bring the beginning, and the marker stays — with exactly a
    // hundred fewer behind it, which is the difference between a bounded ask
    // and the walk that used to drain the whole span on one tap.
    second.tap('[data-expand-some]');
    await second.until('the previous page of records arrives',
      () => second.screen().includes('record-450'), 30000);
    expect(second.screen()).not.toContain('record-001');
    expect(second.$('.gapmark')).toBeTruthy();
    expect(missing()).toBe(before - 100);

    // And the whole of it, on the second choice.
    second.tap('[data-expand-all]');
    // The marker going is what says the walk finished, and the assertions wait
    // for it rather than for the first record to appear. A record is on the
    // screen the moment it is fetched and can be evicted again before the walk
    // ends: this conversation is longer than the phone's per-channel cache was
    // built for, so a backfill that evicts from the front as it inserts shows
    // the beginning briefly and then throws it away. Asserting mid-walk passes
    // against exactly that defect.
    await second.until('nothing is left behind the marker', () => !second.$('.gapmark'), 60000);
    // Both ends together, once nothing is still arriving.
    expect(second.screen()).toContain('record-001');
    expect(second.screen()).toContain('record-600');
  });
}, 240000);

/** How many records the marker on `p`'s screen says are still missing, or -1
 *  when there is no marker. "Load all 512" and "Show 512 earlier" both carry
 *  one number, read from the first digit on the control, so one
 *  reader serves the marker in either shape. */
function missingBehindMarker(p: Phone): number {
  const text = p.$('[data-expand-all]')?.textContent ?? '';
  const digits = text.match(/\d+/);
  return digits ? Number(digits[0]) : -1;
}

// Both marker controls are `click` handlers and nothing else, so nothing
// behind the marker may arrive unasked. On the deployed build an entire
// conversation loaded itself twice with nothing tapped, both times on a
// reopen.
//
// A history reply is the only message that moves the walk, and this app only
// ever asks for one from a marker tap or a walk already running. But the
// direct channel a reply comes back on is keyed by device, not by view: a
// reply to a walk the previous instance of the app started — before a
// force-close, or before the session was stopped — lands on whatever screen is
// open when it arrives. Against a gap the reopen has just announced, that is
// indistinguishable from this walk's own next page, and the walk it starts
// runs to the end of the span on its own.
//
// The reply is injected rather than raced: a real one needs a force-close
// timed to the millisecond, and `deliverRawFrame` drives the same
// decrypt-then-dispatch path the socket does.
runIf('a history reply nobody asked for does not walk the gap', async () => {
  await story('gap-waits', async (stack) => {
    const first = new Phone(stack);
    await first.open();
    const modelId = await stack.startResident('gappy');
    await first.until('the session is listed', () => first.$(`[data-model="${modelId}"]`), 10000);
    first.openResident(modelId);
    await first.until('the session screen is open', () => first.$('[data-chat]'));

    await first.untilTakesMessages(modelId);
    // More than the opening tail, and more than a page behind it, so the
    // two-button marker renders at all.
    first.typeInto('[data-chat]', 'say-a-lot');
    first.slide('[data-send]');
    await first.until('the resident has said all of it',
      () => first.screen().includes('record-600'), 60000);

    // A second phone, which is what a reopen actually is: its own empty cache,
    // opening on the tail and told about the rest as a gap. The first phone
    // watched every record arrive live and proves nothing here.
    const phone = new Phone(stack);
    await phone.open();
    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 15000);
    phone.openResident(modelId);
    // The end of the conversation, not merely the marker. The marker rides the
    // truncation notice and the tail follows it down the same channel, so a
    // story that injects as soon as the marker appears is injecting into a
    // channel whose cache is still empty — and the tail's own first frame then
    // arrives as a live frame past a phantom cursor, moving the marker for a
    // reason that has nothing to do with what is under test.
    await phone.until('the end of the conversation is on screen',
      () => phone.screen().includes('record-600'), 20000);
    expect(phone.$('[data-expand-some]')).toBeTruthy();
    expect(phone.$('[data-expand-all]')).toBeTruthy();
    expect(phone.screen()).not.toContain('record-001');
    const before = missingBehindMarker(phone);
    expect(before).toBeGreaterThan(100);

    // Near the start of the announced span, which is where a reply from an
    // interrupted "Load all" would have been. Its own text is nothing the
    // conversation contains, so every assertion below is about records that
    // came off the server rather than about this frame.
    phone.deliverRawFrame({
      op: 'history',
      channel: `trace/${modelId}`,
      frames: [{
        v: 1, channel: `trace/${modelId}`, model_id: modelId, seq: 5, ts: Date.now(),
        type: 'trace', content_type: 'application/json',
        body: { type: 'assistant', message: { role: 'assistant', content: [{ type: 'text', text: 'a-page-from-a-walk-nobody-started' }] } },
      }],
    });

    // The marker moves synchronously if it moves at all: `advanceGap` announces
    // its successor span and asks for the next page in the same turn. Read
    // before the wait as well as after, so a failure says whether the walk
    // started, not only what it finished.
    expect(missingBehindMarker(phone)).toBe(before);

    // Long enough for a walk against this stack to have run every page of the
    // span — the tap below covers a hundred records in well under this.
    await testWindow(5000, 'a walk nobody asked for would have run every page of the span in this');

    // Nothing was tapped, so the marker is still there offering both choices
    // and nothing older than the tail has arrived.
    expect(phone.$('[data-expand-some]')).toBeTruthy();
    expect(missingBehindMarker(phone)).toBe(before);
    // Well outside the opening tail, and — unlike the very first records —
    // still inside what the phone's per-channel cache holds after a walk of
    // the whole span, so this is an assertion about records that did not
    // arrive rather than about records that arrived and were evicted again.
    expect(phone.screen()).not.toContain('record-100');

    // And the marker still works: one tap, one page, the rest left behind.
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

    // The content, not the absence of the marker: a marker can disappear for
    // many wrong reasons, and only one of them is the record arriving.
    await phone.until(
      'the whole of the enormous record is on the screen',
      () => phone.screen().includes('BEGIN-') && phone.screen().includes('-END'),
      30000,
    );
    expect(phone.screen()).not.toContain('too large to send');
  });
}, 120000);

// The harness emits its init record at the start of every turn (measured
// against the real one: one process fed two messages produced two, carrying
// the same session_id) — rendered as a note in the conversation it used to
// read as though the session restarted on every message sent. The folder
// belongs in the header instead, named once for as long as the screen is
// open, and the two turns below are the point: a story that sent only one
// message could not tell "never announces a session" from "does not
// announce it the first time".
runIf('the session names its folder once, not on every message', async () => {
  await story('no-restart-banner', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await stack.startResident('rho');

    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));

    // Named once, where it is true for the whole session.
    await phone.until('the header names the folder', () => phone.$('[data-session-context]')?.textContent?.includes('rho'), 15000);

    await phone.untilTakesMessages(modelId);
    for (const text of ['first', 'second']) {
      phone.typeInto('[data-chat]', text);
      phone.slide('[data-send]');
      await phone.until(`the resident answers ${text}`, () => phone.screen().includes(`echo: ${text}`), 15000);
    }
    // Two turns, and the conversation never claims a session started.
    expect(phone.screen()).not.toContain('session started');
  });
}, 90000);

// jsdom returns zero for every measurement, so it cannot show that the back
// button stays pinned to the top of the screen while the page scrolls — that
// is `check:targets`'s job. What this story can assert is the thing that
// matters to the operator on the far side of the pinning: after a long
// conversation, tapping the way out still takes them out of the session.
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

    // Not merely present: it still takes the operator out of the session.
    phone.tap('[data-back]');
    await phone.until('the session list is back', () => phone.$(`[data-model="${modelId}"] .rowhit`), 10000);
  });
}, 120000);

// The whole point of the approval broker, driven the way a person meets it: a
// resident stops mid-turn to ask, the phone shows what it is asking about, and
// a tap unblocks the process on the server.
//
// Nothing short of this story can say the card works. The card's unit tests
// hand it an item and watch it call a handler; `check:targets` measures it in
// a real browser and never taps anything. Neither can tell whether the frame
// the tap sends is signed for the right action, whether the control plane
// finds the request it names, or whether the harness on the other side is ever
// let go — and there are two processes and a signature between the button and
// the answer.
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
    // What is being asked, not merely that something is pending. A card that
    // shows a tool name and hides the command asks someone to grant authority
    // over something they cannot read.
    expect(phone.screen()).toContain('the-command-in-question');

    // The resident is *held*, which is the whole point of the broker and the
    // one thing a card on a screen does not say by itself. The fixture answers
    // every message it is given; this one it has not answered, because it
    // cannot go on until a decision reaches its stdin. Deterministic rather
    // than a race: the request the card was built from was the last thing the
    // harness wrote before it parked.
    expect(phone.screen()).not.toContain('echo: ask-permission');

    phone.tap('[data-approve]');

    // The resident's own words for what it received: signed on the phone,
    // verified by the tunnel, matched to a pending request by the control
    // plane, and written into the harness's stdin. Four stories here make that
    // round trip; this is the one that makes it with nothing else going on.
    // The others each vary one thing — a refusal instead of an allow, an
    // answer instead of a decision, a link that dropped while the question was
    // open — and read as those variations only because this one has shown the
    // undisturbed path works.
    await phone.until('the resident was let go',
      () => phone.screen().includes('decision-was-allow'), 20000);

    // And the resident's own turn goes on, which is what "let go" means: the
    // message that asked is answered only now, on the far side of the decision.
    await phone.until('the turn the question interrupted continues',
      () => phone.screen().includes('echo: ask-permission'), 20000);

    // And the trace carries the outcome, which is what makes the transcript
    // honest about a decision a person made from somewhere else.
    await phone.until('the outcome is in the trace',
      () => phone.$('[data-approval-resolved="walkthrough-req-1"]'), 20000);
    expect(phone.$('[data-approval-resolved="walkthrough-req-1"]')?.getAttribute('data-approval-outcome'))
      .toBe('allowed');
    // The card stops offering a decision once the request has one.
    expect(phone.$('[data-approve]')).toBeNull();
  });
}, 90000);

// The other half of the same loop, and not a symmetry exercise: a refusal has
// to reach the harness as a refusal. Allow and deny travel the same wire in
// different shapes, and the shape the harness is handed is the only thing that
// decides whether the command runs — a deny that arrived as an allow would look
// identical everywhere on the phone.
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

    // The refusal in the harness's own words, not merely a `deny` behaviour:
    // an expiry is a deny too, and the message is the only thing that tells the
    // model which of the two happened — whether a person refused it or nobody
    // was there. Reading one for the other is how a model comes to retry
    // something it was told not to do.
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

// A question is the third decision and the only one that carries the
// operator's own words. It has no channel of its own on the permission wire —
// the answer reaches the model as the text of a deny — so nothing short of
// reading it back out of the harness proves the words survived the trip.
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
    // A question, drawn as one: what was asked, and the options as answers.
    // Allow and Deny here would be the projection having read the request as an
    // ordinary tool permission, which is a card that cannot answer it.
    expect(phone.screen()).toContain('Do you prefer tabs or spaces?');
    expect(phone.$('[data-option="Tabs"]')).not.toBeNull();
    expect(phone.$('[data-option="Spaces"]')).not.toBeNull();
    expect(phone.$('[data-approve]')).toBeNull();
    expect(phone.screen()).not.toContain('echo: ask-a-question');

    // One question taking one answer sends on the tap; there is no second step
    // to confirm what the tap already said.
    phone.tap('[data-option="Spaces"]');

    await phone.until('the resident is told what the operator chose',
      () => phone.screen().includes('approval channel: Spaces'), 20000);
    // The option that was not tapped did not travel with it. A card whose
    // buttons all send the same thing would satisfy every assertion above.
    expect(phone.screen()).not.toContain('approval channel: Tabs');
    await phone.until('the turn the question interrupted continues',
      () => phone.screen().includes('echo: ask-a-question'), 20000);

    await phone.until('the outcome is in the trace',
      () => phone.$('[data-approval-resolved="walkthrough-req-2"]'), 20000);
    const resolved = phone.$('[data-approval-resolved="walkthrough-req-2"]');
    // Answered, not declined — they are the same `deny` on the wire and
    // opposite things in a transcript someone reads later.
    expect(resolved?.getAttribute('data-approval-outcome')).toBe('answered');
    expect(resolved?.textContent).toContain('Spaces');
    expect(phone.$('[data-option="Spaces"]')).toBeNull();
  });
}, 90000);

/** The prefix the operator's answer reaches a Claude harness under
 *  (`ANSWER_PREFIX`, `crates/tunel-cp/src/approval.rs`). The permission channel
 *  has no answer field at all, so an answer travels as the *message* of a deny
 *  and this sentence is the only thing that tells the model it was answered
 *  rather than refused. */
const ANSWER_PREFIX = '[tunel] The operator answered from the remote app approval channel: ';

/** The prefix the operator's card-level note reaches that same harness under
 *  (`NOTE_PREFIX`, same file), without its leading newline — which is a
 *  separator, not part of the sentence, and is not reliably a character by the
 *  time a record has been rendered as a row.
 *
 *  Written out here rather than imported, because that side is Rust and this
 *  side is TypeScript, and written out at all because the marking *is* the
 *  mechanism. One string carries everything on this channel, so a note cannot
 *  be structurally apart from the answer; what it can be is separately
 *  labelled. A story that only checked the sentence arrived somewhere would
 *  pass with the label gone — and a note read as more of the answer to the
 *  first question is precisely what a field of its own exists to prevent. */
const NOTE_PREFIX = '[tunel] The operator also left a note about the whole request, '
  + 'which is not an answer to any single question: ';

/** What the harness says it was handed, taken from its own report.
 *
 *  `fake-harness.sh` prints `decision-was-<behavior> | <message>` for every
 *  control response that reaches its stdin, which is the only place on this
 *  side that speaks for the *far* end of the exchange: the phone's picture of
 *  what it sent, the signed frame, the pending record and the resolution row
 *  are all this side of the shim, and every one of them can be right while the
 *  bytes written into the harness are wrong.
 *
 *  Sliced to the end of the screen rather than to the end of the record: the
 *  turn goes on after the decision, so whatever follows is the resident's own
 *  next words. Every assertion below indexes within this by the two prefixes,
 *  so the tail costs nothing. */
function decisionHandedToHarness(phone: Phone): string | null {
  const screen = phone.screen();
  const at = screen.indexOf('decision-was-');
  return at < 0 ? null : screen.slice(at);
}

// The Claude half of the note box, which had unit and integration tests and no
// story. A card asking more than one question offered nowhere to type at all —
// the operator hit that within hours of a deploy — and the fix cannot be a
// field per question: the answer travels back as one joined string with
// nothing in it saying which question a typed piece belongs to, so a
// per-question field would invite an answer that silently reached the wrong
// question. One box, about the whole card.
//
// What is asserted is what the *harness* was handed, and it is asserted as one
// contiguous reading rather than as "the words are on the screen somewhere".
// Two failures are invisible any other way. A note appended to the answer
// unlabelled reads to the model as more of the answer to the first question —
// every screen assertion still passes, and the model acts on a preference
// nobody expressed. And a note folded into `reply` is cut at its commas by the
// adapter that files each piece under the question whose option it matches, so
// the sentence below carries a comma on purpose.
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

    // Three questions really were asked, which is the condition the box is
    // drawn on — a card of one has a field beside its own question instead, so
    // a story that met one would assert nothing about this box at all.
    expect(phone.all(`${card} .approval-ask`)).toHaveLength(3);
    await phone.until('the card offers one box for the card as a whole',
      () => phone.$(`${card} input[data-answer-note]`), 15000);
    expect(phone.all(`${card} input[data-answer-note]`)).toHaveLength(1);
    // And no field per question, which is the shape that was rejected. Every
    // question here offers options, so a per-question field would only be there
    // if something had put one there.
    expect(phone.all(`${card} input[data-answer-text]`)).toHaveLength(0);
    // The resident is held: the fixture answers every message it is given, and
    // this one it has not, because it cannot go on until a decision reaches its
    // stdin.
    expect(phone.screen()).not.toContain('echo: ask-three-questions');

    // Two of the three answered, the third left alone — an operator answering
    // what they have an opinion about. The untouched question is what makes the
    // reply below a specific string rather than every label on the card.
    phone.tap(`${card} [data-option-key="0:Postgres"]`);
    phone.tap(`${card} [data-option-key="1:Later"]`);

    // A comma in it on purpose: the joined reply is taken apart at `", "` on
    // the way to the model, so a note carried inside it would arrive in halves
    // — and `Later` is a label on this very card, which is how a fragment
    // becomes a choice nobody made.
    const NOTE = 'after the freeze, and tell me before you run the migration';
    phone.typeInto(`${card} input[data-answer-note]`, NOTE);
    phone.tap(`${card} [data-answer]`);

    await phone.until('the harness was told what the operator decided',
      () => decisionHandedToHarness(phone), 25000);
    // Waited on separately, because these are two different failures: a
    // decision that reached the harness carrying no note at all, and one whose
    // note arrived wrong. The first would otherwise be read off a screen the
    // second half of which had simply not been written yet.
    await phone.until('the note reached the harness',
      () => decisionHandedToHarness(phone)?.includes(NOTE), 25000);
    const handed = decisionHandedToHarness(phone)!;

    // An answer, not a refusal. Both are `deny` on this channel and the message
    // is the only thing that tells them apart — a model that reads one for the
    // other retries what it was told not to do.
    expect(handed.startsWith('decision-was-deny')).toBe(true);
    expect(handed).not.toContain('The operator declined this from the phone');

    // The answer, whole and in card order.
    expect(handed).toContain(`${ANSWER_PREFIX}Postgres, Later`);
    // The note, whole and under its own label.
    expect(handed).toContain(`${NOTE_PREFIX}${NOTE}`);

    // And the two are apart, which is the requirement and the one thing the
    // two assertions above cannot say between them: everything the harness was
    // given as the answer to the questions is exactly the two labels that were
    // tapped. A note appended unlabelled, or folded into the reply, lands in
    // this span and nowhere else.
    const answered = handed.slice(
      handed.indexOf(ANSWER_PREFIX) + ANSWER_PREFIX.length,
      handed.indexOf(NOTE_PREFIX),
    );
    expect(answered.trim()).toBe('Postgres, Later');
    // Stated as its own assertion as well, because it is the requirement
    // rather than a detail of the string above: the sentence never stands as
    // an answer in its own right.
    expect(handed).not.toContain(`${ANSWER_PREFIX}${NOTE}`);
    // The question nobody answered contributed nothing. `On` is short enough
    // to appear inside other words, so it is looked for the way it would
    // travel — as a piece of the joined reply.
    expect(answered).not.toContain('On');
    expect(answered).not.toContain('SQLite');

    // The turn goes on, which is what an answer is for: the message that asked
    // is answered only now, on the far side of the decision.
    await phone.until('the turn the question interrupted continues',
      () => phone.screen().includes('echo: ask-three-questions'), 20000);

    // And the transcript says a person answered it, rather than that it was
    // declined — the same `deny`, opposite things to read back later.
    await phone.until('the outcome is in the trace',
      () => phone.$('[data-approval-resolved="walkthrough-req-6"]'), 20000);
    expect(phone.$('[data-approval-resolved="walkthrough-req-6"]')
      ?.getAttribute('data-approval-outcome')).toBe('answered');
    expect(phone.$(`${card} [data-answer]`)).toBeNull();
  });
}, 90000);

// The activity map arrives every few seconds while anything is working, and a
// question card is answered by one tap that IS the answer — no second step to
// confirm it. A map that rebuilt the trace would take the button out from
// under the finger between the touch and the click, and the answer would go
// nowhere with nothing said about it. That happened on a phone.
//
// What this story proves that a view test cannot: the *app* hands the session
// view the very same frame objects across an unrelated control frame, so the
// view's decision not to redraw actually fires in the real wiring. jsdom has
// no pointer capture, so the tap here is still atomic and the map cannot land
// mid-gesture — node identity is the honest stand-in, and answering through
// the surviving node afterwards is what proves it is a live control and not
// merely a live reference.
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

    // Delivered rather than waited for: the control plane publishes a map only
    // when one changes, and a resident blocked on a person is not changing.
    // This is the frame it would send when it did — through the real
    // connection, with the channel's own next seq, so `Conn`'s gap bookkeeping
    // stays true.
    phone.deliverRawFrame({
      op: 'frame',
      frame: {
        v: 1, channel: 'control', seq: phone.nextSeq('control'), ts: Date.now(),
        type: 'models', content_type: 'application/json',
        body: { models: [{ id: modelId, state: 'running', last_activity: Date.now(), pending_approvals: 1 }] },
      },
    });
    // The rerender a `models` frame triggers is coalesced onto the next
    // animation frame, so the screen needs that frame before this means
    // anything: without it the assertion passes on a redraw that never ran.
    await nextAnimationFrame();

    expect(phone.$('[data-option="Spaces"]')).toBe(before);

    phone.tap('[data-option="Spaces"]');
    await phone.until('the resident is told what the operator chose',
      () => phone.screen().includes('approval channel: Spaces'), 20000);
  });
}, 90000);

// A resident blocked on a person is the one state the list has to be able to
// show, because it is the state nobody is coming to unless the list says so: a
// session waiting fifteen minutes on an answer looks exactly like one that is
// thinking. The count is the server's, published the moment the request lands
// rather than on the next heartbeat.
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
    // And says it in words on the row, not only in an attribute a test can
    // read: the count exists so that a person scrolling the list can tell the
    // one session that needs them from the ones that do not.
    expect(phone.$(`[data-model="${modelId}"]`)?.textContent).toContain('waiting for you');

    // The count is the pending set, so answering has to retire it. A badge that
    // only ever appears is worse than none: the row would claim every session
    // that has ever asked anything is still waiting.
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

// Why a request and its outcome are two records rather than one mutable one.
//
// The phone is away when the resident asks, so the card cannot reach it live;
// it comes back off the store on the resubscribe. What makes it *answerable*
// when it arrives is that the store carries no outcome for it — the same two
// records are what let a second device, or the same device after a crash, see
// an open question as open. A design that had rewritten one record in place
// would have nothing to replay a still-pending request from.
runIf('a question asked while the phone was away is there, and answerable, when it comes back', async () => {
  await story('approval-replayed', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await stack.startResident('psi');

    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));

    await phone.untilTakesMessages(modelId);
    // The ask has to go down the link that is about to be taken, so the
    // resident waits a second before making its request — otherwise the card
    // races the close and the story is about a card that arrived normally.
    phone.typeInto('[data-chat]', 'ask-in-a-moment');
    phone.slide('[data-send]');
    await phone.until(
      'the message has reached the resident',
      () => phone.$('.tline.is-user:not(.is-undelivered)'),
      15000,
    );
    await phone.holdLinkDown(3000);

    // Read in the same tick the outage ended in — no frame can have been
    // processed yet, so this is the honest statement that the card was produced
    // while nothing was listening.
    expect(phone.$('[data-approval="walkthrough-req-1"]')).toBeNull();

    await phone.until('the card arrives once the link is back',
      () => phone.$('[data-approval="walkthrough-req-1"]'), 30000);
    expect(phone.screen()).toContain('the-command-in-question');
    // Still held on the server, fifteen minutes' worth of it: the outage did
    // not answer the question on the operator's behalf, and the resident has
    // not gone on without one.
    expect(phone.screen()).not.toContain('echo: ask-in-a-moment');

    // And still answerable, which is the whole claim. A replayed card that
    // rendered but could not decide anything would satisfy everything above.
    phone.tap('[data-approve]');
    await phone.until('the resident was let go',
      () => phone.screen().includes('decision-was-allow'), 20000);
    await phone.until('the turn the question interrupted continues',
      () => phone.screen().includes('echo: ask-in-a-moment'), 20000);
    await phone.until('the outcome is in the trace',
      () => phone.$('[data-approval-resolved="walkthrough-req-1"]'), 20000);
  });
}, 120000);

// A resident's shim writes four records about its own troubles, and each is the
// only account the operator gets of the thing it names. Every one of them
// reached the phone as a `JSON.stringify` line — complete, and unreadable.
//
// This is the one of the four a story can produce end to end, because the
// harness can be made to ask for it: a control request of a subtype the shim
// has no projection for. The other three need a harness that will not spawn, a
// spool over its ceiling, or a harness that refuses the permission flag, none
// of which this stack can arrange without becoming a different stack.
//
// What it measures is the whole path — the shim mints the record, the control
// plane stores and publishes it, and the phone draws words. A unit test on
// `toTraceItems` proves the last step against a shape written by hand here; a
// record shape that drifted on the Rust side would pass it and fail this.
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

    // The words a person reads, which is the whole of what changed. Asserted
    // on the screen text rather than on the row's own attributes: a row that
    // carried the right `data-failure` and drew nothing readable inside it
    // would satisfy the query above and tell the operator nothing.
    const row = phone.$('[data-failure="unknown_control_request"]')!;
    expect(row.textContent).toContain('NOT UNDERSTOOD');
    expect(row.textContent).toContain(
      'The harness asked for something tunel can’t answer.',
    );
    // The shim's own account of this particular occurrence, carried through
    // rather than dropped now that there is a sentence above it.
    expect(row.querySelector('[data-failure-reason]')?.textContent)
      .toContain('does not understand');
    // Not a claim about the session's life. `data-lifecycle` answers "what did
    // the control plane record about this session?", and the shim's account of
    // its own adapter is not an answer to it.
    expect(row.getAttribute('data-lifecycle')).toBeNull();
    // And nothing of the record is on the screen as JSON any more.
    expect(phone.screen()).not.toContain('"subtype":"unknown_control_request"');

    // The resident was not left parked on the request it could not have
    // answered — which is why the shim answers it rather than only recording
    // it. The turn carries on.
    await phone.until('the turn goes on',
      () => phone.screen().includes('echo: ask-something-strange'), 20000);
  });
}, 120000);

// A page with no touch listeners leaves every touch to the engine's own gesture
// arbitration, and on iOS that costs the first tap after the keyboard closes.
// The registration is the entire mechanism, so nothing here can be asserted by
// tapping — jsdom has no gesture arbitration and no keyboard. What is checked is
// that the app really does register it on the document, on its own entry path,
// with options that keep it inert: an empty passive capture listener changes
// routing and nothing else.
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
    // The gear is drawn as soon as the app has a screen, which is what this
    // story actually needs — it is about sockets, not about the build id.
    await phone.until('the app is connected', () => phone.$('[data-open-settings]'), 10000);

    const before = phone.openSocketCount();
    phone.dispose();

    // Disposal is immediate and idempotent: a second call must not throw and
    // must not reopen anything on the backoff.
    phone.dispose();
    await testWindow(1500, 'a reconnect on the backoff would have opened a socket in this');

    expect(before).toBeGreaterThan(0);
    expect(phone.openSocketCount()).toBe(0);
  });
}, 60000);

// ---------------------------------------------------------------------------
// The wire boundary: four commands the server now refuses, one story each.
//
// Every one of these is a frame the app will never send. That is the point of
// them — each defect was a malformed command being *acted on* with a field
// silently defaulted, so the only way to reach one is to put the malformed
// frame on the wire deliberately. Two ways of doing that are used below, and
// the choice between them is never cosmetic:
//
//   - `secondDevice()` is a genuinely enrolled second phone, built from the
//     app's own `Conn` and its own identity. Everything it sends is a real
//     signed, encrypted frame over a real Noise session. This is the default,
//     and it keeps the operator's own phone as a pure observer: what it shows
//     afterwards is what a person holding it would see.
//   - `phone.asThisDevice()` sends over the app's own connection, and is used
//     only where the server keys the behaviour on the *sending* device. A
//     device's alerts are exactly that, so the malformed `notify` below cannot
//     come from anywhere else and still be about the bell on this screen.
//
// Nothing here doctors a build. A build made to send a stale frame proves
// nothing about the server, since the thing under test is what the server does
// with bytes it did not choose.

/** A second enrolled device: the app's own `Conn`, its own identity, a real
 *  pairing and a real live session, subscribed to `control` so the acks it is
 *  answered with can be read.
 *
 *  Paired on one connection and resumed on another, the way the app itself
 *  does it (`Phone.open`): `pair()` leaves a socket that only ever reads a
 *  `paired` or an `error`, so a device that stayed on it would send perfectly
 *  well and hear nothing back at all. */
async function secondDevice(stack: Stack): Promise<{
  keys: DeviceKeys;
  conn: Conn;
  /** Every event this device's connection has raised, in order. */
  events: ConnEvent[];
  /** Puts a frame on the wire exactly as composed. The app's own senders all
   *  build well-formed bodies, which is the whole reason this exists: the
   *  frames these stories are about cannot be produced by asking the app
   *  nicely. */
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

/** Whether something was ever on the screen, rather than whether it is on it
 *  now.
 *
 *  The sibling of `latchStatus`, and here for the same reason: the frame-error
 *  banner is retired the moment any later snapshot parses cleanly, and against
 *  a running stack the next activity map is never far away. Polling for it is a
 *  race a story loses on the slow runs — it reports a banner that *was* shown
 *  as absent. Attributes are watched as well as children because the banner is
 *  identified by one. */
function latchPresence(phone: Phone, selector: string): { seen: boolean; stop(): void } {
  const state = { seen: false, stop: (): void => watcher.disconnect() };
  const read = (): void => { if (phone.$(selector)) state.seen = true; };
  const watcher = new MutationObserver(read);
  // Once up front: something already on screen when this is installed is
  // something no mutation will announce.
  read();
  watcher.observe(phone.root, { subtree: true, childList: true, attributes: true });
  return state;
}

// A signed `stop` used to be able to name its victim in the *envelope*, which
// no signature covers: the payload's `model_id` was read where it existed and
// the frame's own was taken where it did not. A command that decides which
// resident dies was therefore a bearer token for stopping anything the sender
// could name, and the operator had signed for none of it.
//
// The frame below is exactly that shape and cannot be produced any other way —
// `Conn.sendStop` fills both fields from one argument, so no build of this app,
// past or future, composes one. What it proves is not only that the stop is
// refused but that the refusal is *visible*: a server that silently dropped
// malformed commands would satisfy the registry check here and leave the
// operator watching a session for a stop that was never going to come.
runIf('a stop whose target was never signed for is refused, and the session says so', async () => {
  await story('stop-without-a-target', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await stack.startResident('alpha');
    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));

    await phone.untilTakesMessages(modelId);
    // Something said before the refusal, so what is asserted below is a mark
    // drawn *into* a conversation rather than the whole of an empty one.
    phone.typeInto('[data-chat]', 'still there');
    phone.slide('[data-send]');
    await phone.until('the resident answers', () => phone.screen().includes('echo: still there'), 15000);

    const other = await secondDevice(stack);
    try {
      // Signed, by a real enrolment, for a stop that names nobody — and
      // carried by an envelope that names this session. The old boundary read
      // the envelope; there is now nothing there for it to read.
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

      // Drawn as a rule across the conversation, not as one more thing
      // somebody said — the same shape the lifecycle marks take, and for the
      // same reason: a refusal in a note bubble is a refusal a reader skims
      // past. The words are the app's own, composed from two machine words the
      // record carries and nothing the sender wrote.
      const mark = phone.$('[data-lifecycle="refused"]')!;
      expect(mark.className).toContain('lifemark');
      expect(mark.querySelector('.rule')).not.toBeNull();
      expect(mark.querySelector('.tbubble')).toBeNull();
      expect(mark.textContent).toContain('REFUSED');
      expect(mark.textContent).toContain('Stop');
      expect(mark.textContent).toContain('something it needs was missing');

      // The session in the envelope is still running: the target was not taken
      // from a field nobody signed. Read from the control plane's own registry
      // and from the resident itself, because the screen alone cannot tell a
      // resident that survived from an activity map that has not caught up.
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

// A blank answer to a question used to be turned into a decline: the store
// recorded a refusal the operator never made, the ack said `resolved`, and the
// model was told no by nobody. A malfunction read as a decision is the same
// mistake the fifteen-minute expiry exists to avoid from the other side — a
// model that reads one for the other stops doing what nothing told it not to.
//
// Three separate things have to hold, and only the first is visible from the
// server: the ack says `invalid`, the card is still answerable, and the harness
// was handed nothing at all. The third is what a view test can never see, and
// it is the one that matters to the model.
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
      // Whitespace only, which is what a card whose Send guard was not there
      // would let through, and what a client one deploy behind still sends.
      // `Conn.sendApproval` carries it as written — the guard that keeps one
      // off the wire lives on the card, not on the connection — so this is a
      // frame the app's own code composes, from an enrolment the server
      // accepts.
      other.conn.sendApproval(modelId, 'walkthrough-req-2', { decision: 'answer', reply: '   ' });

      // The server's own word for it, read off the connection that asked. A
      // `resolved` here is the whole defect: the phone would take the buttons
      // off a card nobody had answered.
      await until(
        'the server answers the blank reply',
        () => other.events.find(
          (e) => e.kind === 'approval' && e.state === 'acknowledged',
        ) as Extract<ConnEvent, { kind: 'approval' }> | undefined,
        20000,
      ).then((e) => expect(e.result).toBe('invalid'));

      // Nothing reached the harness. It is parked in `await_decision` and says
      // `decision-was-…` for anything it is handed, so its silence is the only
      // direct evidence there is that the model was told nothing rather than
      // told no — and the turn the question interrupted has not resumed.
      expect(phone.screen()).not.toContain('decision-was-');
      expect(phone.screen()).not.toContain('approval channel:');
      expect(phone.screen()).not.toContain('echo: ask-a-question');
      // And nothing was written into the account either: an outcome record
      // would say the request had been settled by somebody.
      expect(phone.$('[data-approval-resolved="walkthrough-req-2"]')).toBeNull();

      // Still answerable, which is the claim. Not "still drawn": the operator
      // answers it for real, from the card that was left up, and the resident
      // goes on — a card that had been quietly retired underneath would leave
      // every assertion above true and this one impossible.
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

// The defect the operator actually reported, and the hardest kind to notice: a
// `notify` whose `on` was `"true"` or `1` had its value defaulted to `false`,
// so a tap meant to switch alerts on switched them off and persisted it. The
// only symptom was a toggle that would not move, and nothing anywhere said why.
//
// It has to be this device that sends it. The daemon takes the device from the
// Noise session and never from the body — that is what lets `notify` go
// unsigned at all — so a malformed one from anybody else is about somebody
// else's bell and could not reproduce this.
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

      // Asked for properly first, and confirmed by the server: the bell is drawn
      // only from the `notify_state` echo, so this is a round trip that landed.
      // What follows has to leave it exactly here.
      phone.tap(`[data-model="${modelId}"] [data-bell]`);
      await phone.until('the server confirms the session may wake this phone',
        () => bell() === 'on', 10000);

      const said = latchPresence(phone, '[data-frame-error]');
      try {
        // `"true"` and `1`: the two shapes a client one version out sends, and
        // the two `as_bool()` answers `None` for. Both used to be read as *off*.
        for (const on of ['true', 1]) {
          phone.asThisDevice((conn) => conn.sendNotify(modelId, on as unknown as boolean));
        }

        // Said, rather than swallowed. The sentence on this banner is the app's
        // generic one and names nothing about alerts — that is a known gap and
        // not this story's to assert away — but a refusal the operator is never
        // told about is precisely the state that made the original defect
        // invisible, and this is the screen saying something happened.
        await until('the app says the server refused something', () => said.seen, 15000);

        // The durable half, and the one a person can still read tomorrow: the
        // refusal is a mark in the session's own trace, in the phone's words.
        // Two of them, because two frames were refused — a boundary that refused
        // the first and then quietly accepted the rest would pass a check for
        // "at least one".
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

        // The whole of the symptom, on the screen it appeared on: the bell is
        // where the operator left it. Not defaulted off, and not written at all.
        phone.tap('[data-back]');
        await phone.until('the list is back', () => phone.$(`[data-model="${modelId}"]`), 10000);
        expect(bell()).toBe('on');

        // And nothing is wedged: the control still moves when it is asked
        // properly, which is what tells "refused and left alone" apart from
        // "refused and broken".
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

// `PROTO_V` is 2. A client greeting with 1 — or with no version field at all,
// which is what every app predating the field sends — is refused after the
// handshake, told so, and hung up on. There is no grace period: two accepted
// schemas means two paths through the one arm that decides what a device may
// send, and a second path there is how containment has twice been lost here.
//
// The greeting is built by hand because the app cannot send an old one, and a
// build doctored to send a stale greeting would prove nothing about the server.
// Everything else is the real thing: a real Noise handshake, a real enrolment,
// the app's own `Conn`.
//
// **What is deliberately not asserted here is a screen.** The refusal's own
// sentence reaches the operator verbatim only on a fresh pairing; on the
// reconnect path `ServerMsg::Error` renders the app's generic banner, which
// names no version and gives no instruction. That is known, accepted, and owed
// to a later round — a story asserting the sentence on that screen would be
// asserting something this build does not draw.
runIf('a client speaking the old schema is refused, and told which versions', async () => {
  await story('old-schema-client', async (stack) => {
    // The stack answers the current app perfectly well, so nothing below can
    // be a server that was simply broken.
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

    // Pairing, from an app with no version field at all. This is the state
    // every installed copy is in at the moment of the bump, and the one path
    // where the server's own sentence reaches a person unchanged: `Conn.pair`
    // rejects with it, and the pairing screen shows what it is given.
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
    // Both numbers, because "out of date" without them is unfalsifiable from
    // the operator's side: they cannot tell a stale app from a server that
    // never deployed. And the instruction, because the phone is dead until
    // they follow it.
    expect(refusal).toContain('This app is out of date');
    expect(refusal).toContain('Force-close it and open it again');
    expect(refusal).toContain(`server v${PROTO_V}`);
    expect(refusal).toContain('this app v1');

    // A refused pairing costs the operator nothing: the check sits before the
    // one-time token is redeemed, so the same token still enrols a current
    // client. A version gate that burned the token would leave the operator
    // with a dead app *and* a spent invitation.
    const current = new Conn({
      keys: generateDeviceKeys(), cache: new TraceCache(4),
      connect: () => wsTransport(stack.wsUrl),
    });
    const paired = await current.pair(bundle(staleToken));
    expect(paired.deviceId.length).toBeGreaterThan(0);
    current.dispose();

    // And the reconnect path, which is where an already-enrolled phone meets
    // the bump: enrolled while current, then coming back on the old schema.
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
      // The handshake completes — it has to, or the refusal could not be
      // encrypted and the check would be an oracle anyone opening a socket
      // could query — so `resume()` resolves and the refusal arrives after it.
      await stale.resume(state);
      const told = await until(
        'the server refuses the stale client in words',
        () => seen.find((e) => e.kind === 'error') as Extract<ConnEvent, { kind: 'error' }> | undefined,
        15000,
      );
      expect(told.message).toContain('This app is out of date');
      expect(told.message).toContain(`server v${PROTO_V}`);
      expect(told.message).toContain('this app v1');
      // And hung up on, rather than left holding a socket a server will never
      // answer again. The app hears that as the link going, which is what puts
      // it on its reconnect backoff.
      await until(
        'the connection is closed on it',
        () => seen.some((e) => e.kind === 'status' && e.state === 'reconnecting'),
        15000,
      );
    } finally {
      stale.dispose();
    }

    // The current app was never disturbed by any of it.
    expect(phone.$(`[data-model="${modelId}"]`)).not.toBeNull();
  });
}, 120000);

/** A transport that greets the server the way an older app did.
 *
 *  The greeting is the only text this client ever sends — every frame after it
 *  is binary — so swapping the first string send is the whole of it, and the
 *  handshake, the enrolment and every frame are the app's own code doing its
 *  real work. Rewriting it here rather than in `wire.ts` is deliberate: a build
 *  made to send a stale greeting says nothing about what the server does with
 *  bytes it did not choose. */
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

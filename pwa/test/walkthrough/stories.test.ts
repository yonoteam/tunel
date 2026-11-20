// @vitest-environment jsdom
//
// The walkthrough: user stories, driven end to end.
//
// Every defect the operator found on the device passed the whole suite. The
// unit tests call view functions with hand-made arguments and assert through
// `data-` attributes, so a control can be present, wired, and entirely inert
// with every test green; `check:targets` measures real geometry but renders one
// screen at a time and never asks whether anything changed after a tap. What
// was missing was a test that uses the app: a real server, the real entry
// point, one thing after another in the order a person does them.
//
// A story here is allowed to be slow. It boots a control plane and a resident.
// That is the price of the only kind of test that would have caught these.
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

/** Resolves after the next animation frame has run. The app coalesces every
 *  redraw onto one (`render-schedule.ts`), and a redraw asked for before this
 *  is called runs ahead of it — so this is the moment a screen read is
 *  evidence of what that redraw drew. */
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

// The operator reads this number to tell a fix that did not work from a fix
// that never arrived, so it has to come from the running code itself. It used
// to be looked up from `caches.keys()`, which names a cache the worker has
// filled — a build can be in the cache and not yet executing, and jsdom has no
// Cache Storage at all, so the tag simply did not appear here. Asserting the
// bundle's own compile-time identity is on the screen is what makes the header
// a statement about what is running.
runIf('the app says which bundle it is running', async () => {
  await story('build-id', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();

    // The build id moved off the landing page onto Settings, where it sits
    // beside the server and a sentence saying what it is for. It is a
    // diagnostic — the thing you reach for when an update does not seem to have
    // landed — not something to read while scanning a list of sessions.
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

    // A turn from before this visit, so what the reopen has to show is
    // history rather than something just typed.
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));
    await phone.untilTakesMessages(modelId);
    phone.typeInto('[data-chat]', 'remember this');
    phone.slide('[data-send]');
    await phone.until('its work is on the screen', () => phone.screen().includes('echo: remember this'), 15000);
    phone.tap('[data-back]');

    // Reopening must not start from nothing: the history is still the history.
    phone.openResident(modelId);
    await phone.until('the history is there again', () => phone.screen().includes('echo: remember this'), 10000);
  });
}, 60000);

runIf('a message to a running session is answered', async () => {
  await story('chat', async (stack) => {
    // Started after the app is open, so this story is about chat alone: a
    // session that was already running before the app opened is the *other*
    // story, and it must not be able to fail this one too.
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

// Claude closes every turn with a `result` whose text is, nearly always, the
// assistant's last message word for word, and the phone used to draw both —
// every answer twice, the second time with a duration after it. The record
// still arrives and is still stored; only the drawing goes. So the story reads
// the record out of the phone's own cache, to know the turn really ended, and
// then counts what the screen shows.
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
    // A beat past the arrival, so a second drawing would have had its render.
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

    // Scoped to the user's own *delivered* line (`.tline.is-user:not(.is-undelivered)`),
    // not the screen as a whole: the fake harness echoes the sent text back
    // inside its reply ("echo: what is in this folder?"), and a plain
    // substring check on the whole screen would pass on that echo alone even
    // if the user's own message were never recorded. Excluding
    // `.is-undelivered` matters too — `chatFailureRow` renders the operator's
    // own typed text through the *failure* marker (`tline is-user
    // is-undelivered`), so a regression that reports every send as failed
    // would still satisfy a bare `.tline.is-user` check.
    await phone.until(
      'the words the user typed are in the trace',
      () => phone.all('.tline.is-user:not(.is-undelivered)').some((el) => el.textContent?.includes('what is in this folder?')),
      15000,
    );

    // The other half of the same guarantee: a record the harness injects into
    // its own conversation — a skill's body, say — is the same shape on the
    // wire as what was just confirmed above, and must not join it. The fake
    // harness answers this trigger word with a `user`-typed record carrying
    // no `tunel_origin` marker, the way a real skill invocation would.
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

    // A tap on the control must do nothing at all — not a tap on the knob, not
    // a click on the track. The whole decision is that a half-typed line
    // cannot reach a working resident's stdin by accident, and there is no
    // taking one back once it has.
    phone.tap('[data-send]');
    phone.brush('[data-send]');
    expect((phone.$('[data-chat]') as HTMLTextAreaElement).value).toBe('hello from a slide');

    // Long enough for a message that had been sent to have come back: the
    // resident answers a chat within a few hundred milliseconds, and every
    // other story in this file waits well under this for one.
    await testWindow(1500, 'a message that had been sent would have come back in this');
    expect(phone.all('.tline.is-user:not(.is-undelivered)').some((el) => el.textContent?.includes('hello from a slide'))).toBe(false);
    expect(phone.screen()).not.toContain('echo: hello from a slide');

    phone.slide('[data-send]');

    // Scoped to the user's own *delivered* line rather than the screen as a
    // whole: the fake harness echoes the sent text back inside its reply, so
    // a plain substring check would pass on that echo alone even if the
    // message the operator typed were never recorded. `:not(.is-undelivered)`
    // matters here specifically: `chatFailureRow` renders the same typed text
    // through `tline is-user is-undelivered` when a send fails, so a bare
    // `.tline.is-user` check cannot tell a delivered send from a failed one.
    // And the field is emptied, the way a sent message leaves it.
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
    // The trigger phrase the fake harness reads before it answers with a
    // tool_use record (fixtures/fake-harness.sh) — a disclosure this test can
    // tap has to come from a real trace, not a hand-made Frame.
    phone.typeInto('[data-chat]', 'use-a-tool please');
    phone.slide('[data-send]');
    await phone.until('a tool disclosure appears', () => phone.$('[data-tool="Bash"] summary'), 15000);

    // The row has to say what the resident did. On the device every one of these
    // rendered as a blank strip: present, tappable, and unreadable.
    const tool = phone.$('details.tool');
    expect(tool).not.toBeNull();
    const summaryText = (tool!.querySelector('summary')?.textContent ?? '').trim();
    expect(summaryText.length).toBeGreaterThan(0);
    expect(tool!.querySelector('summary .toolrow')).not.toBeNull();

    // Tapped, not set: the unit tests assign `.open` directly, which proves
    // the *state* survives a rebuild but not that the *control* does — a
    // click toggling a real <details> through the browser's own disclosure
    // behaviour is the path only this story can exercise.
    phone.tap('[data-tool="Bash"] summary');
    expect((phone.$('[data-tool="Bash"]') as HTMLDetailsElement).open).toBe(true);

    // Every row on screen, by node, before a second exchange arrives. A count
    // cannot tell "the new records were appended" from "every row was thrown
    // away and rebuilt to look the same", and the difference is the whole
    // reason the disclosure below is still open: what the reader has invested
    // in a row — an expanded `<details>`, options chosen on a card, a finger
    // already down on a control — lives on the node, not in the markup.
    const rowsBefore = Array.from(document.querySelectorAll('[data-tail] > [data-key]'));
    expect(rowsBefore.length).toBeGreaterThan(0);
    // Every tail in the document, each with what it says about its own
    // rebuilds. Read either side of the exchange below so the assertion can
    // say what happened *in that window*: the tail records why it last drew
    // itself in full, and a count taken twice says whether that rebuild
    // belongs to this exchange or to an older one a splice has since drawn
    // over. Without it a failure says only that two identical-looking rows are
    // different objects, which is several candidate causes and no way to tell
    // them apart afterwards.
    //
    // Every tail and not this phone's, because the row query above is
    // document-wide and each story leaves its phone's screen attached to the
    // document — so the rows compared below are a concatenation across every
    // story that has opened a session in this file, and a row that moved need
    // not be a row of this one.
    const tailsNow = (): string => Array.from(document.querySelectorAll('[data-tail]'))
      .map((t, i) => `#${i}${phone.root.contains(t) ? '(this phone)' : ''}`
        + ` rows=${t.querySelectorAll(':scope > [data-key]').length}`
        + ` rebuilds=${t.getAttribute('data-tail-rebuilds')}`
        + ` last=${t.getAttribute('data-tail-rebuild')}`)
      .join('; ');
    const tailsBefore = tailsNow();

    // A second frame, driven by a real incoming record rather than a second
    // call to a view function.
    phone.typeInto('[data-chat]', 'still there');
    phone.slide('[data-send]');
    await phone.until('the model answers again', () => phone.screen().includes('echo: still there'), 15000);

    expect((phone.$('[data-tool="Bash"]') as HTMLDetailsElement).open).toBe(true);

    // The rows that were there are still there, and still the same nodes: a
    // record arriving costs its own row, not one destroyed and one created per
    // record already in the conversation. On a long conversation that price
    // was paid again on every record.
    const rowsAfter = Array.from(document.querySelectorAll('[data-tail] > [data-key]'));
    expect(rowsAfter.length).toBeGreaterThan(rowsBefore.length);
    // Everything known about why a row might not be the node it was, in one
    // string, because a failure here is read once and cannot be re-run.
    //
    // Whether the row is still in the document is the question that splits the
    // two kinds of failure, and it is asked first: a row that is *gone* was
    // destroyed by a rebuild, and the tail it belonged to says which rebuild
    // and why. A row still in the document was destroyed by nothing — the two
    // lists are merely no longer aligned, because something above it in
    // document order gained or lost a row, which the per-tail counts locate.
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

    // What every deploy does, while the resident sits waiting for its user.
    const linkedBefore = stack.cpLinks();
    await stack.restartControlPlane();
    // The premise of the whole story, so it is checked rather than assumed:
    // a helper that returns before the replacement has linked up turns this
    // into a story about a control plane that never went away.
    expect(stack.cpLinks()).toBe(linkedBefore + 1);

    // Back to the list and in again, which is both what a person does while
    // waiting for something to come back and the one place the app shows that
    // the control plane is answering at all: the list is drawn from the
    // activity map, and a restarted control plane publishes a fresh one.
    phone.tap('[data-back]');
    await phone.until('the restarted control plane reports the session', () => {
      const row = phone.$(`[data-model="${modelId}"]`);
      return row && row.textContent?.toLowerCase().includes('running');
    }, 20000);
    phone.openResident(modelId);
    await phone.until('the session screen is open again', () => phone.$('[data-chat]'));

    // The resident redials on a floor of its own (a quarter of a second), and
    // nothing on this side can see when it has: a message the control plane
    // cannot deliver is now acked as such (see the story below, which sends
    // into exactly this gap on purpose) rather than merely logged, but this
    // story is about the ordinary case — a message that lands once the
    // redial has actually happened. Two seconds is eight of those intervals —
    // long enough that a failure below is the resident never coming back, not
    // this story being quicker off the mark than any person could be.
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
    // Connected first, so the refusal below is the kill's and never the
    // launch's: both read "not connected", and only one is this story.
    await phone.untilTakesMessages(modelId);

    // Not the documented stop (that goes through the phone's own Stop button
    // and this story is not about that path) — a bare kill of the resident's
    // shim, the same as the OOM killer or an out-of-band `systemctl kill`
    // would do. See `killResident`. It is also the deterministic stand-in for
    // the launch-ack race (a message sent before a just-launched resident's
    // shim has dialled back in): both reach the control plane exactly the
    // same way, `send_to_resident` finding no entry in `self.shims` and
    // answering "not connected" — this is the reachable, non-flaky way to
    // reproduce that refusal in a story.
    //
    // Nothing between here and the tap below awaits anything, so the app's
    // own view of this model cannot have moved: an updated activity map
    // saying the resident is gone can arrive on the wire at any moment after
    // the kill, but processing it takes a turn of the event loop this
    // synchronous stretch never yields. That is what keeps Send routed at
    // `onSend` — a plain chat — rather than at the mode flip sending it to
    // `onResume` instead, which is a different ack entirely.
    stack.killResident(modelId);

    const input = phone.$('[data-chat]') as HTMLTextAreaElement;
    phone.typeInto('[data-chat]', 'are you there?');
    phone.slide('[data-send]');
    // The field clears the instant Send is slid, same as a delivered send —
    // the ack has not answered yet, so there is nothing wrong to show back.
    expect(input.value).toBe('');

    // Not delivered must not look delivered: a sent message over a silent
    // screen reads exactly like a model thinking, which is the defect this
    // story exists to catch.
    await phone.until(
      'the message is marked undelivered rather than sitting silent',
      () => phone.$('[data-chat-status="undelivered"]'),
      10000,
    );
    expect(phone.screen()).toContain('are you there?');

    // And not lost: the text comes back to the composer, where it can be
    // sent again, rather than surviving only in the failed-delivery bubble
    // above it. Losing what someone typed on a phone is worse than the
    // refusal itself, which at least tells the truth.
    expect(input.value).toBe('are you there?');
    expect(phone.$('[data-send]')?.getAttribute('aria-disabled')).toBe('false');
  });
}, 60000);

// Sliding Send while the phone has no link used to throw out of the gesture:
// the words stayed in the box, nothing said they had not gone, and the slide
// looked as if it had done nothing. The operator chose the existing
// "could not be delivered" line and keeping the text, over holding the
// message and sending it on reconnect: "For your 1, yes, the recommended one."
runIf('a message slid with no link says it was not delivered, keeps the words, and is not sent later', async () => {
  await story('send-no-link', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await stack.startResident('nu');
    await phone.until('the new session appears on the list', () => phone.$(`[data-model="${modelId}"]`), 10000);
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));
    await phone.untilTakesMessages(modelId);
    // The resident is reachable before the link goes, so a message that is
    // not delivered below is the link's doing, not a resident still starting.
    phone.typeInto('[data-chat]', 'before the outage');
    phone.slide('[data-send]');
    await phone.until('the model answers while the link is up',
      () => phone.screen().includes('echo: before the outage'), 15000);

    const liveBefore = phone.connectionTransitions('live');
    phone.takeLinkDown();
    // A positive signal that the link is gone, never a fixed interval.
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

    // And held in the app's own state, not only in this textarea: a shell
    // built afresh for the session starts from them.
    phone.tap('[data-back]');
    await phone.until('back on the list', () => !phone.$('[data-chat]'));
    phone.openResident(modelId);
    await phone.until('the session screen is open again', () => phone.$('[data-chat]'));
    expect((phone.$('[data-chat]') as HTMLTextAreaElement).value,
      'a rebuilt composer still holds the words').toBe('are you there?');

    phone.restoreLink();
    await phone.until('the link is live again', () => phone.connectionTransitions('live') > liveBefore, 20000);
    // Chats reach the resident in the order they leave, so the answer to one
    // sent now is the point by which a held message would have arrived first.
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

/** Starts a session the way the operator does: the folder picker, a name, and
 *  Create & launch. Returns the model id the control plane assigned it, read
 *  off the screen the launch lands on — which is where a launch takes you, and
 *  the only place a story that never asked the server directly can learn it.
 *
 *  Stopping is why this exists rather than the shortcut of asking the server:
 *  a resident is stopped through the launcher that started it, and outside
 *  systemd that is whichever *process* launched it. A session started from a
 *  `tunel-cp start` on the side belongs to a process that has already exited,
 *  so a stop from the app can only report that there was nothing to stop. On
 *  the server both paths are systemd and the distinction does not arise; here
 *  it is the difference between a story about stopping and a story about
 *  nothing. */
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
  // `[data-chat]` proves the screen navigated, not that the trace pipe from
  // this newly spawned resident to this device is live end to end — the
  // control plane spawns the resident before it sends this launch's ack
  // (launch_and_ack in daemon.rs starts the process first, then publishes),
  // so a from-zero subscribe racing that spawn is exactly the case worth
  // proving here. A message and its answer are what a reader actually looks
  // at, so that is what this waits on. The same race can have the resident's
  // own shim not yet dialled back in to the control plane at all, which
  // answers a chat sent into it "not connected" rather than delivering it, so
  // the message goes once the resident reads running and not before.
  await phone.untilTakesMessages(modelId);
  phone.typeInto('[data-chat]', 'still there');
  phone.slide('[data-send]');
  await phone.until('the resident answers on the newly opened session',
    () => phone.screen().includes('echo: still there'), 20000);
  return modelId;
}

/** Adds an independently named resident to an already occupied canonical
 *  workspace through the actual picker. This helper intentionally does not write a second directory: the
 *  registry assertion in the end-to-end story below checks the paths the server
 *  actually accepted. */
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

/** Records every value a status attribute takes while a request is in flight.
 *
 *  A confirmation is retired by the next authoritative projection that can
 *  account for it: a later valid models snapshot for a successful resume, or
 *  a list that no longer carries a removed row. Polling for a short-lived
 *  answer is a race a story loses on fast runs, so this catches each value as
 *  it happens instead. */
function latchStatus(phone: Phone, attr: string): { seen: string[]; stop(): void } {
  const seen: string[] = [];
  const read = (): void => {
    const value = phone.$(`[${attr}]`)?.getAttribute(attr);
    if (value && !seen.includes(value)) seen.push(value);
  };
  // Once up front: an answer already on screen when this is installed is one
  // no mutation will announce.
  read();
  const watcher = new MutationObserver(read);
  watcher.observe(phone.root, { subtree: true, childList: true, attributes: true });
  // Callers that need an acknowledgement must wait for that exact value
  // before stopping: an external registry predicate can become true before
  // the corresponding control frame reaches the phone.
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
    // The screen the stop lands on is the one the session can be picked up
    // from, without going anywhere: the same screen changes what it offers.
    await phone.until('the session offers to be picked up', () => phone.$('[data-pick-up]'));

    // The "Resumed" confirmation must be seen from its signed ack even if the
    // activity stream already says Running; a later valid models snapshot is
    // what retires it.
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
    // The interaction shell accepts Starting so it can offer Stop/chat, but
    // the activity state and registry must independently settle to Running.
    await phone.until('the phone activity map confirms Running',
      () => phone.activityState(modelId) === 'running', 30000);
    await phone.until('the server registry confirms Running',
      () => stack.registryState(modelId) === 'running', 30000);

    // A valid activity publication after the ack, not the row that happened
    // to be current when the ack arrived, retires its success feedback.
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

    // The server's own answer to this device's signed resume, seen on screen —
    // not merely inferred from the activity map having changed its mind.
    expect(resumed.seen).toContain('resumed');
    // And the screen it was explaining does not keep narrating it.
    expect(phone.$('[data-resume-result="resumed"]')).toBeNull();
  });
}, 120000);

// The state pill says what the session is *now*. It has never said what
// happened to it, so a conversation read back an hour later ran the words
// spoken before a stop straight into the words spoken after a pick-up, with
// nothing between them — two different processes, minutes or days apart,
// presented as one unbroken exchange. That is the defect this story is about,
// and it is not visible from any screen that only shows the current state.
//
// The transitions themselves are the server's business and are pinned there
// (`crates/tunel-cp/src/lifecycle.rs`'s marks table, and the drain's own
// tests). What only this layer can answer is whether they survive the round
// trip and arrive as something a reader can see: through the registry, the
// drain, the store, the link and this app's own renderer, onto a screen.
runIf('a session that stopped and was picked up says so in its own trace', async () => {
  await story('lifecycle-in-trace', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await launchFromTheApp(phone, 'zeta');
    // What the resident said before the boundary, so the assertions below are
    // about a mark *between* records rather than about an empty trace.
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

    // Reopened from scratch rather than read off what this screen happened to
    // catch live. A phone that was elsewhere for the whole stop sees only what
    // a fresh subscribe replays from the store, and that is the honest test of
    // whether the boundary is durably in the account rather than a transient.
    phone.tap('[data-back]');
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));
    await phone.until(
      'both boundaries are in the replayed history',
      () => phone.$('[data-lifecycle="stopped"]') && phone.$('[data-lifecycle="resumed"]'),
      20000,
    );

    // In the order they happened, and after what the resident said before
    // them: a trace is an account, and an account whose sentences are out of
    // order is a different claim about the session than the true one.
    const lines = phone.all('[data-line]');
    const at = (attr: string): number => lines.findIndex((l) => l.getAttribute('data-lifecycle') === attr);
    const spoke = lines.findIndex((l) => (l.textContent ?? '').includes('echo: still there'));
    expect(spoke).toBeGreaterThanOrEqual(0);
    expect(at('stopped')).toBeGreaterThan(spoke);
    expect(at('resumed')).toBeGreaterThan(at('stopped'));

    // Drawn as a rule across the conversation and not as one more thing
    // somebody said. The words matter and so does the shape: these two rows
    // used to be note bubbles, sitting in the same column and the same outline
    // as a remark, which is exactly how a reader comes to skim past the one
    // row that says the two halves either side of it are not continuous.
    const stopped = phone.$('[data-lifecycle="stopped"]')!;
    expect(stopped.className).toContain('lifemark');
    expect(stopped.querySelector('.rule')).not.toBeNull();
    expect(stopped.querySelector('.tbubble')).toBeNull();
    expect(stopped.textContent).toContain('Stopped');
    // The boundary's own clock time, which is what the record carries
    // `state_since` for — not a bare label with no answer to "when".
    expect(stopped.textContent).toMatch(/\d\d:\d\d/);
    expect(phone.$('[data-lifecycle="resumed"]')!.textContent).toContain('Resumed');
  });
}, 120000);

runIf('a half-typed message survives the session being stopped under it', async () => {
  await story('draft', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await launchFromTheApp(phone, 'epsilon');

    // The slider used to rename itself to "Pick it up" the moment a session
    // stopped underneath it. It no longer does — a stopped session gets its
    // own Pick up button below the composer, and the slider's own job (send
    // this text, now as a resume prompt) has not changed — so this checks the
    // label survives the mode flip below, on both sides of it.
    const sendLabel = (): string | null | undefined =>
      phone.$('[data-send] .slider-label')?.textContent;
    expect(sendLabel()).toBe('Send');

    // Typing, then a stop lands and the screen changes what it offers — the
    // moment a `replaceChildren()` between two differently-keyed shells took
    // whatever was in the composer with it, and on a phone dismissed the
    // keyboard as well.
    const shell = phone.$('[data-session]');
    const composer = phone.$('[data-chat]') as HTMLInputElement;
    const sendSlider = phone.$('[data-send]');
    phone.typeInto('[data-chat]', 'half a thought');
    phone.slide('[data-stop]');
    await phone.until('the session shows as stopped', () => phone.$('[data-pick-up]'), 25000);

    // The value alone could be true of a rebuilt composer that was handed the
    // draft back. What must hold is that nothing was rebuilt: the same nodes,
    // still there, now offering Pick up instead of Stop.
    expect(phone.$('[data-chat]')).toBe(composer);
    expect(phone.$('[data-session]')).toBe(shell);
    expect(composer.value).toBe('half a thought');
    expect(shell?.getAttribute('data-mode')).toBe('stopped');

    // The slider that survived the flip is still called Send, not Pick it
    // up: the stopped session's own dedicated button says that instead.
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
    // A message the resident answers after a pause, so a real frame lands
    // after the field is free again — the window a half-typed second message
    // has to survive.
    phone.typeInto('[data-chat]', 'speak-in-a-moment');
    phone.slide('[data-send]');

    const field = phone.$('[data-chat]') as HTMLTextAreaElement;
    phone.typeInto('[data-chat]', 'first line\nsecond line\nthird line');
    expect(field.rows).toBe(3);

    // A frame arriving must not take the half-typed message or its height —
    // the same shell-reuse guarantee `renderSession` gives the plain-text
    // draft, now checked against a box that has grown past one row.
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

    // A second resident is a real activity map arriving while the first
    // session is the screen being looked at — the map is what selects this
    // screen's mode, its state pill and the folder in its header, so every one
    // of them lands as a redraw over a composer with something in it. Nothing
    // is injected here: the control plane publishes a fresh map because
    // something about it genuinely changed.
    const second = await stack.startResident('chi');
    // Every map that follows a launch, not only the first: the row is
    // republished as the new resident's first output moves `last_activity`,
    // and each of those is a redraw over the composer.
    await phone.until('the map carrying the second session has arrived', () => phone.activityState(second));
    await phone.activityMapSettled();
    // The redraw a `models` frame asks for is coalesced onto an animation
    // frame rather than run synchronously (render-schedule.ts), so the screen
    // needs that frame before anything below is evidence of what it drew.
    await nextAnimationFrame();

    // The value alone would also be true of a composer rebuilt and handed its
    // text back. What has to hold is that nothing was rebuilt: the same nodes,
    // still there. This is the assertion the iOS keyboard depends on, and the
    // only part of it any test in this repo can see.
    expect(phone.$('[data-chat]')).toBe(composer);
    expect(phone.$('[data-session]')).toBe(shell);
    expect(composer.value).toBe('half a thought');

    // And the map really did land while that screen was up: this row is on the
    // list because the map that carried it was applied, and there is no other
    // way for it to be there.
    phone.tap('[data-back]');
    expect(phone.$(`[data-model="${second}"]`)).not.toBeNull();

    // Opening the other session starts from *its* composer, empty — a draft
    // belongs to the session it was typed on and to no other. The scrape this
    // replaced keyed what it read on the session being *opened* rather than
    // the one the textarea belonged to, and got away with it only because both
    // screens that can open a session clear the root before this point. What
    // is asserted here was true before and has to stay true; it is now true
    // because of where the draft is keyed rather than because of what two
    // other view modules happen to do first.
    phone.openResident(second);
    await phone.until('the second session is open', () => phone.$(`[data-session="${second}"]`), 10000);
    expect((phone.$('[data-chat]') as HTMLTextAreaElement).value).toBe('');

    // Back to the first, whose composer is a new node — the shell was replaced
    // twice over — so the words can only have come from what the app itself
    // was holding, which is what the composer reported as they were typed.
    phone.tap('[data-back]');
    await phone.until('the list is back', () => phone.$(`[data-model="${first}"]`), 10000);
    phone.openResident(first);
    await phone.until('the first session is open again', () => phone.$(`[data-session="${first}"]`), 10000);
    const reopened = phone.$('[data-chat]') as HTMLTextAreaElement;
    expect(reopened).not.toBe(composer);
    expect(reopened.value).toBe('half a thought');
    // Sendable, not merely present: a restored draft that left Send disabled
    // would be a message the operator has to touch before it will go.
    expect(phone.$('[data-send]')?.getAttribute('aria-disabled')).toBe('false');
  });
}, 120000);

runIf('a session that is finished with is removed, and the folder is not', async () => {
  await story('remove', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    // A second session, left running throughout: it is what the running row's
    // refused Remove is about, and it is the row that must still be there at
    // the end. A story that removes the only session cannot tell "removed the
    // one I asked for" from "removed everything".
    const running = await stack.startResident('kappa');

    const modelId = await launchFromTheApp(phone, 'iota');

    // Removal is refused while a resident is alive, so the story has to stop
    // it the way a person does before it can ask for it to go.
    phone.slide('[data-stop]');
    await phone.until('the server confirms the stop', () => phone.$('[data-stop-result="stopped"]'), 25000);
    // The direct-one route stays in the conversation; the stopped header
    // action is driven by the current activity row, not by the stop ack alone.
    await phone.until('the stopped session gets its accessible header Remove action',
      () => phone.$('[data-session-remove]'), 10000);
    expect(phone.$('[data-session-remove]')?.getAttribute('aria-label')).toBe('Remove iota');
    expect(phone.$('[data-edit]')).toBeNull();

    phone.tap('[data-session-remove]');
    await phone.until('the confirmation is up', () => phone.$('[data-confirm-forget]'));
    // The reassurance names the real directory the real server reported, not
    // a string this test handed the view.
    expect(phone.$('[data-confirm-forget]')?.textContent).toContain('iota');
    expect(phone.$('[data-confirm-forget]')?.textContent).toContain('files are untouched');

    // The link drops with the sheet still up, against a real server — where
    // this defect actually lived. The app-model link-loss transition disarms
    // removal; the direct header action and its sheet both withdraw.
    phone.dropLink();
    await phone.until('the link loss withdraws the header action', () => !phone.$('[data-session-remove]'));
    expect(phone.$('[data-confirm-forget]')).toBeNull();

    await phone.until('the live link restores the eligible header action',
      () => phone.$('[data-session-remove]'), 20000);
    // Not just hidden by the render-time guard: the confirmation is gone and
    // only a fresh tap opens a new one.
    expect(phone.$('[data-confirm-forget]')).toBeNull();
    phone.tap('[data-session-remove]');
    await phone.until('the confirmation is up again', () => phone.$('[data-confirm-forget]'));

    phone.tap('[data-confirm-yes]');
    // The header action goes when the control plane's own activity map no
    // longer carries its eligible row; the registry check proves the server
    // did the work too.
    await phone.until('the session is retired by the server', () => stack.registryState(modelId) === 'absent', 25000);
    await phone.until('the header action is gone with its row', () => !phone.$('[data-session-remove]'), 10000);
    expect(phone.$('[data-confirm-forget]')).toBeNull();
    phone.tap('[data-back]');
    await phone.until('the other resident remains on the workspace landing',
      () => phone.$(`[data-resident-open="${running}"]`), 10000);
    expect(phone.$(`[data-resident-open="${modelId}"]`)).toBeNull();

    // The whole promise of the sheet: the working directory is still there.
    expect(existsSync(path.join(stack.dir, 'work', 'iota'))).toBe(true);

    // And it stays gone across a restart of the control plane, which is what
    // every deploy does.
    //
    // The restart has to be made to *show*, or this proves nothing: polling
    // for a row that is already absent passes just as well against a control
    // plane that never came back. So the story asks the restarted one for
    // something only it can produce — a session it registered itself — and
    // reads the activity map that arrives with it. That map is built by
    // re-reading the registry from disk, so a forget that only removed the
    // record in memory puts `iota` right back into it.
    const linkedBefore = stack.cpLinks();
    await stack.restartControlPlane();
    // Asserted, not assumed. A restart helper that returns before the
    // replacement has linked up — or before it has started at all — leaves
    // everything below reading as a pass while proving nothing.
    expect(stack.cpLinks()).toBe(linkedBefore + 1);

    const afterRestart = await stack.startResident('lambda');
    await phone.until('the restarted control plane publishes what it has',
      () => phone.$(`[data-model="${afterRestart}"]`), 20000);
    expect(phone.$(`[data-model="${modelId}"]`)).toBeNull();
    expect(phone.$(`[data-model="${running}"]`)).toBeTruthy();
  });
}, 120000);

/** Taps a control and says whether anything on the screen changed.
 *
 *  This is the assertion the unit tests cannot make. They check that a control
 *  is present and that its handler fires; a button can pass both while sitting
 *  in the wrong place, rendering at 24px, or doing nothing a user could ever
 *  see. Four separate controls reached the phone that way. */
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

/** The same question for the two controls that are no longer tapped at all.
 *  Asked the same way, because "it fires its handler" is exactly what the four
 *  inert controls could already say for themselves. */
const slideChangesTheScreen = (phone: Phone, selector: string): Promise<boolean> =>
  changesTheScreen(phone, selector, () => phone.slide(selector));

runIf('every control does something you can see', async () => {
  await story('taps', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await stack.startResident('zeta');
    await phone.until('the session appears on the list', () => phone.$(`[data-model="${modelId}"]`), 10000);

    // The bell, which is the one control on the list whose state is not this
    // app's to decide. Nothing is drawn optimistically: the tap sends an ask,
    // the daemon stores it against this device and answers with the whole set
    // it now holds, and only that answer moves the shape. So a bell that reads
    // `on` here is a round trip that completed — which no unit test can say,
    // since the set it asserts against is the one it handed in.
    const bell = () => phone.$(`[data-model="${modelId}"] [data-bell]`)?.getAttribute('data-bell');
    // Off until it is asked for: a phone woken for every resident on the
    // server is a phone whose alerts stop meaning anything.
    expect(bell()).toBe('off');
    phone.tap(`[data-model="${modelId}"] [data-bell]`);
    await phone.until('the server confirms the session may wake this phone', () => bell() === 'on');
    // And the app says the one thing the bell cannot. The document a story runs
    // in has no PushManager at all — the position an iPhone is in before the app
    // is installed to the Home Screen — so the routing is on and nothing here
    // can receive the result. A lit bell and silence is the failure this line
    // exists to stop being invisible.
    expect(phone.$('[data-alerts-blocked]')).toBeTruthy();
    expect(phone.$('[data-alerts-blocked]')?.textContent).toContain('Alerts are off. To turn them on allow notifications.');

    // And back: the same tap undoes it, which is the difference between a
    // toggle and a door that only opens.
    phone.tap(`[data-model="${modelId}"] [data-bell]`);
    await phone.until('the server confirms it may not', () => bell() === 'off');
    // With nothing asked for, there is nothing to warn about.
    expect(phone.$('[data-alerts-blocked]')).toBeNull();

    // The list, and the picker it opens.
    expect(await tapChangesTheScreen(phone, '[data-new-resident]')).toBe(true);
    await phone.until('the folder picker is listing', () => phone.$('[data-launch-here]'), 10000);

    // Create & launch with nothing named is not a tap that goes nowhere: it
    // is refused up front, and naming a folder is what makes it available.
    // The failure this guards is a control that looks identical either way.
    expect((phone.$('[data-create-launch]') as HTMLButtonElement).disabled).toBe(true);
    phone.tap('[data-harness="claude-code"]');
    expect((phone.$('[data-create-launch]') as HTMLButtonElement).disabled).toBe(true);
    phone.typeInto('[data-resident-name]', 'eta');
    expect((phone.$('[data-create-launch]') as HTMLButtonElement).disabled).toBe(true);
    phone.typeInto('[data-new-dir]', 'eta');
    expect((phone.$('[data-create-launch]') as HTMLButtonElement).disabled).toBe(false);

    expect(await tapChangesTheScreen(phone, '[data-close-browser]')).toBe(true);
    await phone.until('the workspace landing is back', () => phone.$('[data-new-resident]'));

    // A session, from its own screen.
    expect(await tapChangesTheScreen(phone, `[data-model="${modelId}"] .rowhit`)).toBe(true);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));

    // Send with an empty composer is refused the same way, so the same guard
    // applies: it is unavailable until there is something to send. It carries
    // that on aria-disabled rather than the `disabled` property, having stopped
    // being a button when it became a control you have to mean.
    expect(phone.$('[data-send]')?.getAttribute('aria-disabled')).toBe('true');
    await phone.untilTakesMessages(modelId);
    phone.typeInto('[data-chat]', 'anyone home');
    expect(phone.$('[data-send]')?.getAttribute('aria-disabled')).toBe('false');
    expect(await slideChangesTheScreen(phone, '[data-send]')).toBe(true);

    // The turn is let finish before the session is stopped, and that is not
    // tidiness. A harness states its model in an `init` record at the head of
    // every turn, the shim turns that into a `SessionStarted`, and the daemon
    // reads one as positive liveness — `HarnessSpoke`, which lifecycle.rs
    // documents as outranking every recorded reason a record has for claiming
    // otherwise, `Stopped` included. So a stop landing while a turn's `init` is
    // still in flight is recorded, marked in the trace, and then *undone* by
    // the record that arrives a moment later: the session flips back to
    // running and never offers the pick-up this story waits for. Reproduced
    // here the first time the walkthrough's fake harness emitted an `init` per
    // turn, which is what the real one does — the race is the product's, not
    // the fixture's, and it is reported rather than worked around anywhere but
    // in this ordering.
    await phone.until('the turn this story started has finished',
      () => phone.screen().includes('echo: anyone home'), 20000);

    expect(await slideChangesTheScreen(phone, '[data-stop]')).toBe(true);
    await phone.until('the session shows as stopped', () => phone.$('[data-pick-up]'), 25000);
    expect(await tapChangesTheScreen(phone, '[data-back]')).toBe(true);
  });
}, 120000);

runIf('a session\'s notifications are remembered by the server, not the screen', async () => {
  await story('bell', async (stack) => {
    // Two phones, each with its own device identity and its own enrolment
    // token — the same way two people, or one person's two devices, would
    // both end up paired to this operator's server.
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await stack.startResident('iota');
    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);

    expect(phone.$(`[data-model="${modelId}"] [data-bell]`)?.getAttribute('data-bell')).toBe('off');
    phone.tap(`[data-model="${modelId}"] [data-bell]`);
    await phone.until('the server confirms the bell is on',
      () => phone.$(`[data-model="${modelId}"] [data-bell]`)?.getAttribute('data-bell') === 'on', 10000);

    // A second phone must not inherit the first one's choice: the opt-in is
    // per device, and this is the assertion that proves the server is keying
    // it that way rather than the screen — or some shared, session-keyed
    // record — remembering it. First, that this is really the same session
    // and not a screen with nothing to show: if the row never appears, an
    // absent bell would prove nothing about per-device state at all.
    const second = new Phone(stack);
    await second.open();
    await second.until('the session is listed', () => second.$(`[data-model="${modelId}"]`), 10000);
    expect(second.$(`[data-model="${modelId}"] [data-bell]`)?.getAttribute('data-bell')).toBe('off');

    // The positive direction, so this cannot pass by the second phone simply
    // rendering nothing: a session the second phone *does* care about, opted
    // into from its own screen, must not drag the first phone's session along
    // for the ride. iota is sitting in the registry right now, lit for the
    // other device — a server that answered a device's `notify_state` from
    // the whole registry rather than that device's own row would light it
    // here too, the moment this phone asks about anything at all.
    const secondModelId = await stack.startResident('mu');
    await second.until('the second session is listed', () => second.$(`[data-model="${secondModelId}"]`), 10000);
    second.tap(`[data-model="${secondModelId}"] [data-bell]`);
    await second.until('the server confirms the second phone\'s own bell',
      () => second.$(`[data-model="${secondModelId}"] [data-bell]`)?.getAttribute('data-bell') === 'on', 10000);
    expect(second.$(`[data-model="${modelId}"] [data-bell]`)?.getAttribute('data-bell')).toBe('off');

    // And the first phone never heard a thing about any of it: its own state
    // is exactly what it asked for, nothing more and nothing less, while the
    // second phone was busy opting into a session of its own.
    expect(phone.$(`[data-model="${modelId}"] [data-bell]`)?.getAttribute('data-bell')).toBe('on');
  });
}, 120000);

// The picker used to relabel its launch control "Start a second session here"
// for a folder that already had a resident in it, and the daemon refused every
// such launch outright — the count behind the label and the predicate behind
// the refusal are the same one. The unit test asserted the label changed;
// nothing tapped it and read what came back. This story is that tap.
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

// A launch with the name left empty is named after its folder, and a folder
// that already has a resident of that name gives the next free number. The
// phone predicts the name in the field's placeholder, but the server is the
// one that names it, so the story launches for real and reads the name back
// off the landing — what the server published, not what the phone guessed.
runIf('a nameless launch beside a resident named after its folder is called "<folder> 2"', async () => {
  await story('nameless-second', async (stack) => {
    // Started at the desk with no name, so the server already named it "rho".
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
    // A third resident joins the other two on the landing, by name; there is
    // no separate page to tap through to.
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

    // The first resident is an ordinary eligible removal. The second becomes
    // eligible by state too, but its transcript is still held by a terminal,
    // which the server must refuse without forgetting either record.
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
      // With nothing ticked the Remove button is Cancel, and it is the way
      // back out; a tick turns it into Remove again.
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
      // The question and nothing else: the count is the residents ticked.
      expect(phone.$('[data-bulk-confirmation]')?.textContent).toContain('Remove 2 residents?');
      phone.tap('[data-bulk-confirm-send]');
      // Confirming leaves edit mode at once; the refusal arrives afterwards as
      // one red line on the landing naming the resident the server kept.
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

    // Two sends to a Claude child, then the child's reply to this Codex
    // coordinator. Claude never confirms reading a message, so each send must
    // be answered `delivered` at once: a sender left to wait out
    // MESSAGE_OUTCOME_DEADLINE (20 s) per send could not finish inside this
    // bound, and the fake coordinator refuses any other outcome.
    const roundtripStarted = Date.now();
    phone.typeInto('[data-chat]', 'fixture:coordinator-roundtrip');
    phone.slide('[data-send]');
    await phone.until('the coordinator receives a correlated resident reply',
      () => phone.screen().includes('fixture coordinator exchange='), 10000);
    expect(Date.now() - roundtripStarted).toBeLessThan(10000);
    // Keyed by message, so what each message reads is asserted apart from how
    // many rows it takes — the row count has its own assertion below.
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
    // The control plane stores one record per delivery stage of a message,
    // all under one message id. This is the sending side's own conversation
    // (two sends from it, one reply to it), and each message is one row
    // however many of its stages are stored, carrying the final stage.
    const rowsPerMessage = new Map<string, number>();
    for (const row of phone.all('[data-coordinator-message]')) {
      const id = row.getAttribute('data-coordinator-message') ?? '';
      rowsPerMessage.set(id, (rowsPerMessage.get(id) ?? 0) + 1);
    }
    expect(rowsPerMessage.size).toBe(3);
    expect([...rowsPerMessage.entries()].filter(([, count]) => count !== 1)).toEqual([]);
    // The raw envelope is not part of the conversation.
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

    // The fake Codex replacement must remain before its thread-registration
    // response until this story releases the file barrier. A missing or
    // ignored barrier makes the durable phase pass straight through to
    // effective and fails the awaiting-registration assertion below.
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

    // Operator, verbatim: "in the conversation there were 2 'Spawned' buttons.
    // Tapping one ... sends me to the 'Spawned' view with the list of all
    // sub-agents while the other one sends me to the one that counted". The
    // production spawn outcome in the owner's conversation is named for the
    // child it opens, nothing in that conversation reads bare `Spawned`, and
    // the link lands on that exact child.
    await phone.until('the spawn outcome link is named for the child',
      () => phone.$(`[data-tail] [data-open-spawned-child="${childId}"]`)?.textContent === 'Open delegated-child', 10000);
    expect(phone.all('[data-tail] button').filter((button) => button.textContent?.trim() === 'Spawned')).toHaveLength(0);
    phone.tap(`[data-tail] [data-open-spawned-child="${childId}"]`);
    await phone.until('the typed link opens exactly that child', () => phone.$(`[data-session="${childId}"]`), 10000);
    expect(phone.$('[data-back]')?.textContent).toBe('‹ Spawned');
    // The other side of the same three messages: the child received two and
    // sent one. One row per message here too.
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

    // Hard Stop is scoped to the coordinator's own execution unit. The child
    // ancestry above came only from production launch_resident, not registry
    // fixture edits; keep proving the independent child can still work after
    // the owner has positively stopped.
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
    // Two levels under the browse root, the way an operator's own project
    // tree would nest — the picker has to carry the trail through both.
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

    // What the phone is holding right now still shows `beta` — the tap below
    // asks the real server to browse into it a moment after it stops
    // existing on disk, the same as a folder another device removed, or a
    // session's own directory going away under it.
    rmSync(path.join(workDir, 'alpha', 'beta'), { recursive: true });

    phone.tap('[data-dir="beta"] .rowhit');
    await phone.until('the server refuses the vanished folder', () => phone.$('[data-browse-error]'), 10000);

    // The frame a real refusal sends is the one that omits `root` — a unit
    // test can only stage that by hand, and staging it wrong would prove
    // nothing. The trail must still say where the phone actually is, not the
    // folder that was refused, and not a single crumb waiting for the next
    // good listing to repair it.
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
      // The row being listed is the *first* of a burst of map frames, not the
      // last: the control plane re-publishes it as the resident's first output
      // moves `last_activity`. A valid map frame clears the frame-error flag by
      // design, so a bad frame injected inside that burst has its banner erased
      // before a coalesced redraw can paint it whenever the machine is slow —
      // this story passed alone and failed under a parallel full run on exactly
      // that, twice. Let the burst end so the injected frame is the map's last
      // word until the assertions below have read the screen.
      await phone.activityMapSettled();

      // A real server's own types make this shape impossible to send — this is
      // what a version skew across a deploy looks like, not a hostile message
      // — so the only way to prove the app survives one is to hand it one
      // directly. `models` is present but not a list of rows, which is the
      // shape `?? []` used to let straight through.
      //
      // The seq is the channel's real next one, not an arbitrary jump: `Conn`
      // records a gap purely from `seq`, before it knows anything about
      // whether the frame it belongs to is even readable, and a jump ahead
      // would leave that bookkeeping believing frames are missing that were
      // never sent.
      phone.deliverRawFrame({
        op: 'frame',
        frame: {
          v: 1, channel: 'control', seq: phone.nextSeq('control'), ts: Date.now(),
          type: 'models', content_type: 'application/json', body: { models: 'not an array' },
        },
      });

      // The rerender a `models` frame triggers is coalesced onto the next
      // animation frame (render-schedule.ts), not run synchronously — so the
      // screen has to be given a real tick to actually redraw from whatever
      // `models` ended up holding before either assertion below means anything.
      //
      // Waited for rather than slept through. A fixed 200ms is a bet on how
      // long a coalesced frame takes, and it is a bet this file loses whenever
      // the suite is run in parallel: this story passed alone and failed on
      // every full run of the walkthrough, always on the banner below and never
      // on the two assertions above it. The wait is bounded, so a banner that
      // genuinely never arrives still fails here rather than hanging.
      await phone.until('the screen redraws from the frame it could not read',
        () => phone.$('[data-frame-error]'), 10000);

      // The session list is what the activity map *is* — ignoring the bad
      // frame has to mean the screen still shows what it had, not a blank
      // list and not a screen that threw.
      expect(phone.$(`[data-model="${modelId}"]`)).not.toBeNull();
      expect(phone.screen()).toContain('nu');
      // And it is not silent about it either: console.error reaches nobody on
      // an installed PWA, so the screen itself has to say something was skipped.
      expect(phone.$('[data-frame-error]')).not.toBeNull();

      // A second, valid activity map — delivered the same way, through the
      // real connection — proves the banner is not stuck: parsing cleanly is
      // what retires it, not a timeout or a dismissal this app does not
      // otherwise have. A real one is not guaranteed within any fixed window
      // here: the control plane only publishes a fresh map when something
      // about it changes, and nothing does in this story, so
      // this is delivered the same way the bad one was rather than waited for.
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

// A session handed to a terminal is the one path where a terminal and the
// phone both have a claim on the same transcript, and what the phone may do
// with it depends on something only the server can measure. The four stories
// below drive that path end to end: each boots its own control plane, hands a
// real resident over with the operator's own command, and then asks the phone
// for what the state permits — and, in one of them, for what it refuses.

runIf('a session handed to a terminal can be picked up again from the phone', async () => {
  await story('handed-off-pick-up', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await launchFromTheApp(phone, 'zeta');

    // The operator, at a terminal on the server, taking the session over. The
    // phone is left where it was — on the session's own screen — because that
    // is where it is when this happens, and what that screen then offers is
    // the whole of the first defect.
    stack.handoffResident(modelId);
    await phone.until(
      'the screen says the session went to a terminal',
      () => phone.$('[data-state="handed-off"]'),
      20000,
    );
    // A label, not a refusal: the same screen offers a way back in, and only
    // that one. A screen with both would leave the operator choosing between
    // stopping something that is already down and picking up something that
    // may still be held.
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

    // The server's own answer to this device's signed resume, and the server's
    // own record of what it did — a screen that flipped to "running" off a
    // stale activity map would satisfy the wait above and neither of these.
    expect(resumed.seen).toContain('resumed');
    await phone.until(
      'the server registry confirms the picked-up resident is Running',
      () => stack.registryState(modelId) === 'running',
      30000,
    );
    expect(stack.registryState(modelId)).toBe('running');

    // And it is a resident, not a row: it answers. A pick-up that relaunched
    // nothing would leave every assertion above true.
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

    // The independent leaf is handed off, not stopped. It still reaches the
    // same signed single-forget confirmation; the server remains the authority
    // on whether a terminal is attached.
    await phone.until('the handed-off direct session gets its header Remove action',
      () => phone.$('[data-session-remove]'), 10000);
    const remove = phone.$('[data-session-remove]') as HTMLButtonElement;
    expect(remove.disabled).toBe(false);
    expect(remove.getAttribute('aria-label')).toBe('Remove eta');

    phone.tap('[data-session-remove]');
    await phone.until('the confirmation is up', () => phone.$('[data-confirm-forget]'));
    expect(phone.$('[data-confirm-forget]')?.textContent).toContain('files are untouched');

    // Latch the phone-side answer before asking the authoritative registry
    // whether deletion finished. The control plane commits the record removal
    // before it publishes the signed ack, so registry absence is not evidence
    // that the app has received (or rendered) `forgotten` yet.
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

    // Removed on the server, not merely gone from a screen: the control plane
    // said so, and its own registry no longer carries the record.
    expect(forgotten.seen).toContain('forgotten');
    expect(stack.registryState(modelId)).toBe('absent');
    // The distinction the confirmation exists to make. The record and the
    // transcript go; the work never does.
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

    // The terminal the operator opened, standing in the process table exactly
    // as `claude --resume <session>` does — the same harness file the control
    // plane launches, carrying the same session id as a whole argument, which
    // is what its scan matches on.
    const terminal = spawn(FAKE_HARNESS, ['--resume', sessionId, '--hold-open'], { stdio: 'ignore' });
    try {
      phone.tap('[data-pick-up]');
      await phone.until(
        'the server says a terminal still has it',
        () => phone.$('[data-resume-result="in-use"]'),
        20000,
      );
      // The row still says what it is, and the refusal does not contradict it:
      // one word per state, and this one names the thing to go and do.
      expect(phone.screen()).toContain('Close it');
      expect(phone.$('[data-state="handed-off"]')).not.toBeNull();
      // Refused before anything moved. A relaunch that had happened and then
      // been reported as a refusal would leave a second writer on a transcript
      // a terminal is already appending to.
      expect(stack.registryState(modelId)).toBe('handed-off');
      // And the way back in is still offered, so the operator can close the
      // terminal and try again without leaving the screen.
      expect(phone.$('[data-pick-up]')).not.toBeNull();
    } finally {
      terminal.kill('SIGKILL');
    }
  });
}, 120000);

// What a terminal actually does with a handed-off session is not observable
// from here: the fixture that stands in for it, `--hold-open`, is silent by
// design (see `handed-off-in-use` above and `fake-harness.sh`), which is
// exactly what a real terminal is too — nothing writes back through the
// control plane while the operator is typing directly into `claude --resume`.
// So this story cannot make the terminal say anything; the question it can
// answer is narrower and just as real: when that silent period ends, does the
// trace say a period was held, or does it read as an unbroken conversation
// with a hole in it that nothing admits to?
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

    // Reopened from scratch rather than read off whatever this screen
    // happened to have live: a phone that was elsewhere for the whole handoff
    // only ever sees what a fresh subscribe replays from the store, and that
    // is the honest test of whether the hole is durably recorded rather than
    // a transient the open screen happened to catch.
    phone.tap('[data-back]');
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));

    // The terminal's own words never made it into the trace verbatim — they
    // cannot, given the fixture above — so the honest minimum is a marker on
    // both ends of the hole: one saying it opened, one saying it closed. A
    // check loose enough to match on the opener alone would have passed while
    // the closer was silently dropped to a colliding sequence, which is
    // exactly what shipped in this round's first draft and what a phone that
    // was watching live, not just one that reopened the session, would also
    // have caught (this story's own `[data-model] .rowhit` reopen is not
    // that — the two-process sequence test that is is in
    // `crates/tunel-cp/tests/alerts.rs`, against the real shape `handoff` and
    // `resume` run in).
    //
    // Asked of the subtype the server actually wrote rather than of the prose
    // beside it. Both are checked — the word the account is keyed on, and the
    // sentence a person reads — but only the first is the marker's identity,
    // and a story that could tell them apart only by their wording would go
    // red every time the wording improved while staying silent if the two
    // subtypes were swapped.
    const opened = phone.$('[data-lifecycle="handed_off"]');
    const closed = phone.$('[data-lifecycle="picked_up"]');
    expect(opened).not.toBeNull();
    expect(closed).not.toBeNull();
    // The hole is what this marker is *for*, so it has to say so: a rule
    // labelled "handed off" and nothing else leaves a reader to work out for
    // themselves that the silence below it is a period nobody recorded.
    expect(opened!.textContent).toContain('Handed off to a terminal');
    expect(opened!.textContent).toContain(
      'Anything said there is not recorded here until it is picked back up.',
    );
    expect(closed!.textContent).toContain('Picked back up from the terminal');
  });
}, 90000);

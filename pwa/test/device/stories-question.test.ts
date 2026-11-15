// The question card that asks for words, measured — real WebKit at real
// iPhone metrics, against the same real `tunneld`/`tunel-cp`/resident stack
// the walkthrough boots.
//
// The walkthrough already proves this card works: a Codex model asks for words
// with nothing to tap, the operator types, and the words reach the harness
// whole. What it cannot say is whether the field and its Send are things a
// thumb can hit, whether the card fits the phone sideways, or whether a tap
// into the field zooms the page. jsdom reports zero for every one of those,
// which is how this project shipped a disclosure control that rendered as a
// blank hairline strip with every gate green.
//
// Three things are therefore only answered here:
//
//   1. that the field and the Send under it are finger targets, wholly on
//      screen — asserted by selector on the card, not on whatever the page
//      happens to contain;
//   2. that the card does not push the screen sideways, in both of its shapes
//      — the plain one and the secret one, which carries an extra line of
//      small print the plain one does not;
//   3. that the computed font size of the field is at least 16px. Below that,
//      iOS Safari zooms the page into a focused field and does not zoom back
//      out when it blurs, so the operator's next tap lands on the browser's
//      zoom handling instead of the control underneath it. The stylesheet says
//      16px; only a real engine says what was actually used, since a control's
//      geometry here can come from the stylesheet or from an inline style.
//
// And, because a control that measures correctly and does nothing is the
// failure this project has shipped four times: each shape is actually answered
// through the real field, with a real tap on Send, and the resident's own
// acknowledgement is waited for.
//
// A pass here is `confirmed in simulator (WebKit, iPhone metrics)`. It is not
// `confirmed on device`: safe-area insets, Web Push and the real iOS keyboard
// are outside what this harness can see at all (`README.md` in this
// directory). In particular nothing below measures what a raised keyboard does
// to this card.
import { test, expect, afterEach } from 'vitest';
import { deviceStory, deviceReady, teardownLiveDeviceStory, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';

// Fires even when a story's own test has timed out, which is exactly when
// `deviceStory`'s own `finally` does not run — see `live` in `screen.ts`. A
// device test file without this hook leaks a real `tunneld`, a real
// `tunel-cp` and any resident the story started on every timeout.
afterEach(async () => {
  await teardownLiveDeviceStory();
});

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

/** The smallest a control may be and still be aimed at with a thumb. */
const FINGER = 44;

/** The smallest a text field's type may be before iOS zooms the page into it
 *  on focus and leaves it zoomed. */
const NO_ZOOM_FONT = 16;

/** Fails unless the control is a finger target and wholly inside the phone.
 *
 *  Size alone is a state a control passes in while being unreachable: 44px
 *  tall with its right edge past the bezel is a control nobody can tap. Both
 *  halves are asserted for that reason, and the viewport is taken from the
 *  page rather than from `IPHONE`'s nominal numbers — the page is what the
 *  finger meets. */
async function assertFingerTarget(screen: Screen, selector: string): Promise<void> {
  const box = await screen.box(selector);
  expect(box.height, `${selector} is a finger target`).toBeGreaterThanOrEqual(FINGER);
  expect(box.width, `${selector} is a finger target`).toBeGreaterThanOrEqual(FINGER);
  const viewport = screen.page.viewportSize()!;
  expect(box.x, `${selector} starts off the left of the phone`).toBeGreaterThanOrEqual(-0.5);
  expect(box.x + box.width, `${selector} runs off the right of the phone`)
    .toBeLessThanOrEqual(viewport.width + 0.5);
  expect(box.y, `${selector} sits above the top of the phone`).toBeGreaterThanOrEqual(-0.5);
  expect(box.y + box.height, `${selector} sits below the bottom of the phone`)
    .toBeLessThanOrEqual(viewport.height + 0.5);
}

/** Starts a Codex resident the way the operator has to — the folder picker, a
 *  name, select Codex inline, then Create & launch.
 *
 *  `Stack.startResident` cannot stand in for this: it drives `tunel-cp start`
 *  without a `--harness`, so every resident it starts is the default harness,
 *  and only a Codex one can pose a question with no options at all.
 *
 *  Returns once the resident has actually answered something. `[data-chat]`
 *  says the screen navigated and nothing more, and the message is resent
 *  rather than sent once because the control plane acks a launch when the unit
 *  starts, before the shim has dialled back in — a chat arriving in that
 *  window is refused outright, by design and with no queue behind it. */
async function launchCodex(screen: Screen, folder: string): Promise<void> {
  await screen.waitForSelector('[data-new-resident]');
  await screen.page.locator('[data-new-resident]').first().tap();
  // Drawn only once the server's first listing has come back; before that the
  // screen is the picker's loading state, with no launch controls on it.
  await screen.waitForSelector('[data-launch-here]');
  await screen.type('[data-resident-name]', folder);
  await screen.type('[data-new-dir]', folder);
  await screen.page.locator('[data-harness="codex"]').tap();
  await screen.page.locator('[data-create-launch]').first().tap();
  await screen.waitForSelector('[data-chat]', 60_000);

  const deadline = Date.now() + 40_000;
  for (;;) {
    await say(screen, 'still there');
    try {
      await screen.waitForText('echo: still there', 4_000);
      return;
    } catch (e) {
      if (Date.now() > deadline) throw e;
    }
  }
}

/** Sends a message from the composer, the way a thumb does: typed into the
 *  real field and slid across the real Send, which takes a pointer capture. */
async function say(screen: Screen, text: string): Promise<void> {
  await screen.type('.composer .field textarea', text);
  await screen.slide('[data-send]');
}

/** The request ids of every approval card on screen, in the order they are
 *  drawn. */
async function cardIds(screen: Screen): Promise<string[]> {
  return screen.page.$$eval(
    '[data-approval]',
    (nodes) => nodes.map((n) => n.getAttribute('data-approval') ?? ''),
  );
}

/** Puts one question to the phone and measures the card it draws, then answers
 *  it through the controls that were measured.
 *
 *  Both shapes go through this, because the difference between them is a line
 *  of small print inside the same card and the risk it carries is a layout one
 *  — a card that fits until something is added under the field. Measuring only
 *  the shape without it would not see that. */
async function askAndMeasure(
  screen: Screen, trigger: string, answer: string, acknowledgement: string, shot: string,
  secret: boolean,
): Promise<{ id: string; fieldHeight: number; sendHeight: number; fontPx: number }> {
  const before = await cardIds(screen);
  await say(screen, trigger);
  await screen.page.waitForFunction(
    (n) => document.querySelectorAll('[data-approval]').length > n,
    before.length,
    { timeout: 30_000 },
  );
  const id = (await cardIds(screen)).find((c) => !before.includes(c))!;
  const field = `[data-approval="${id}"] input[data-answer-text="0"]`;
  const send = `[data-approval="${id}"] [data-answer]`;

  // Waited on separately from the card: a card that arrives and draws no
  // controls at all is exactly the defect this round closed, and it is a
  // different failure from a card that never arrives.
  await screen.waitForSelector(field);
  await screen.waitForSelector(send);

  // Taken before the assertions, so an assertion that fails still leaves a
  // picture of what it was looking at.
  await screen.shot(shot);

  await screen.assertNoOverflow();
  await assertFingerTarget(screen, field);
  await assertFingerTarget(screen, send);
  const fontPx = Number.parseFloat(await screen.computed(field, 'font-size'));
  expect(fontPx, 'the answer field is large enough not to zoom the page')
    .toBeGreaterThanOrEqual(NO_ZOOM_FONT);

  if (secret) {
    // The promise under the field, asserted here rather than after the answer
    // for the same reason the boxes are: the note lives inside the card's
    // controls and is gone the moment the outcome folds them. Its containment
    // is its own measurement — small print that runs off the side of the phone
    // still reports a box inside the viewport, and this is the one sentence on
    // the card the operator most needs to be able to read.
    const note = `[data-approval="${id}"] [data-answer-secret]`;
    expect(await screen.text())
      .toContain('Hidden, and not saved in the conversation.');
    await screen.assertTextInsideItsBox(note);
    // A field that does not echo, in the engine's own words rather than the
    // renderer's.
    expect(await screen.page.locator(field).first().getAttribute('type')).toBe('password');
  }

  // Read while the card is still open. Answering folds it — the field and the
  // Send are gone the moment the outcome lands, and a measurement taken
  // afterwards is a measurement of nothing.
  const fieldHeight = (await screen.box(field)).height;
  const sendHeight = (await screen.box(send)).height;

  // Present, sized — and not inert. Typed into the real field with a real
  // keyboard and sent with a real tap on the control just measured, then
  // waited on until the resident says it got it: three of this project's
  // shipped defects were controls that passed every measurement and did
  // nothing.
  await screen.type(field, answer);
  await screen.page.locator(send).first().tap();
  await screen.waitForText(acknowledgement, 30_000);

  return { id, fieldHeight, sendHeight, fontPx };
}

runIf('a question with nothing to tap is answerable with a thumb, in both of its shapes', async () => {
  await deviceStory('question-card', async (_stack, screen) => {
    await screen.open();
    await launchCodex(screen, 'codex-question');

    // The plain shape: a field that echoes, and a Send under it.
    const plain = await askAndMeasure(
      screen, 'ask-text', 'ship it, but hold the announcement',
      'text-answer-was:', 'question-card-plain', false,
    );

    // The secret shape: the same card with a field that does not echo and a
    // line of small print under it saying what that does and does not
    // promise. Measured after the card above has been answered and folded, so
    // what is measured is one open card and not two stacked.
    const secret = await askAndMeasure(
      screen, 'ask-secret', 'sk-device-4Kd8p1Nw',
      'secret-answer-received', 'question-card-secret', true,
    );

    // The two are the same control with one line added, so a measurement that
    // came out differently for them is a layout finding rather than a pass.
    expect(secret.fieldHeight, 'the secret field is the size the plain one is')
      .toBeCloseTo(plain.fieldHeight, 1);
    expect(secret.fontPx, 'the secret field is the size the plain one is')
      .toBeCloseTo(plain.fontPx, 1);
    expect(secret.sendHeight, 'the secret Send is the size the plain one is')
      .toBeCloseTo(plain.sendHeight, 1);

    // The whole screen once both are answered: the trace behind the cards is
    // what the operator is left looking at, and it is the state a card's own
    // measurements say nothing about.
    await screen.assertNoOverflow();
    await screen.shot('question-card-answered');

    // What the phone shows is the outcome, never the secret. The tunnel's own
    // withholding is measured against the whole trace store by the
    // walkthrough; this is the same claim about the pixels, which is where
    // the promise under the field was made.
    expect(await screen.text()).not.toContain('sk-device-4Kd8p1Nw');
  });
}, 300_000);

// ---------------------------------------------------------------------------
// The shapes with something to tap.
//
// Everything above measures a card with no options at all — the Codex
// `requestUserInput` shape. It is not the card the operator meets most. A
// Claude `AskUserQuestion` always arrives with options, and the control plane
// marks every one of its questions `is_other`, so a single-question card draws
// the options *and* a field beside them; a card asking more than one draws one
// shared note box under all of them instead. Both were measured only by
// `check:targets`, which lays out one hand-made screen in **Chromium** — a
// different engine, at 390px, with no server behind it and no scrolling.
//
// What is new here, and is not a repetition of the story above:
//
//   * a card that offers **two ways to answer at once** — tap an option, which
//     sends on the tap, or type and press Send. Nothing had ever measured the
//     two together, and "they both exist" is not the question: the question is
//     whether a thumb aimed at one can land on the other.
//   * a card with **three questions and a note box below them**, which is
//     taller than the phone. A control that is correct and below the fold is
//     still a control, so the note box is brought into view and measured
//     there; a control that cannot be brought into view at all fails.
//   * the **resolution row's second line**, the operator's note as the trace
//     keeps it. It is a line of someone's own prose in a bubble, which is the
//     exact shape that has escaped its box here before.
//
// Every screen is measured twice: once at this layer's own iPhone 11 metrics
// (414px), and again reflowed to 375px — the narrowest width any iPhone still
// in support renders at, and narrower than the 390px `check:targets` uses. A
// layout that is right once and wrong after a reflow is a phone's normal
// condition, not an edge case.
//
// As above: `confirmed in simulator (WebKit, iPhone metrics)`, never
// `confirmed on device`. Nothing below says anything about safe-area insets or
// a raised keyboard, which this harness cannot see.

/** The narrowest width an iPhone still in support lays out at. Narrower than
 *  the 390px `check:targets` builds its wrapper at, so a card that fits there
 *  can still be wrong here. */
const NARROW_WIDTH = 375;
const NARROW_HEIGHT = 667;

/** Every rect in one page round trip, so the numbers compared against each
 *  other were read at one scroll position.
 *
 *  Measuring two controls with two separate `box()` calls is fine for two
 *  independent facts and wrong for a relationship between them: anything that
 *  scrolls the page between the calls (a control brought into view, a render
 *  landing) moves one rect and not the other, and the overlap arithmetic then
 *  describes a layout that never existed. */
async function rects(
  screen: Screen, selectors: string[],
): Promise<Array<{ x: number; y: number; width: number; height: number }>> {
  const measured = await screen.page.evaluate((sels) => sels.map((s) => {
    const el = document.querySelector(s);
    if (!el) return null;
    const r = el.getBoundingClientRect();
    return { x: r.x, y: r.y, width: r.width, height: r.height };
  }), selectors);
  measured.forEach((r, i) => {
    expect(r, `${selectors[i]} is not on the screen at all`).not.toBeNull();
  });
  return measured as Array<{ x: number; y: number; width: number; height: number }>;
}

/** Scrolls a control into view before it is measured.
 *
 *  A three-question card is taller than the phone, so its note box is below
 *  the fold on arrival — which is ordinary and not a defect. What would be a
 *  defect is a control that cannot be reached at all, and this fails loudly in
 *  that case rather than leaving the next assertion to report a box in a
 *  strange place.
 *
 *  Not a gesture: this is the engine's own `scrollIntoView`, so it says
 *  nothing about whether a thumb-drag reaches the control (see `scrollBy`'s
 *  own note in `screen.ts` about what a non-gesture scroll can and cannot
 *  establish). It establishes only the geometry of the control once it is on
 *  screen, which is what everything below measures. */
async function bringIntoView(screen: Screen, selector: string): Promise<void> {
  await screen.page.locator(selector).first().scrollIntoViewIfNeeded({ timeout: 10_000 });
  // The app rerenders on its own schedule; a frame here lets a render that
  // the scroll raced settle before anything is measured.
  await screen.nextFrame();
}

/** Fails unless a tap at the middle of the control would actually land on it.
 *
 *  Size and position are not reachability. A control can be 48px tall, wholly
 *  inside the phone, and still have something painted over its middle — and
 *  every geometric assertion in this file would pass while the finger hit the
 *  other thing. This is the same `elementFromPoint` check `Screen.tap` makes
 *  before it dispatches, asked of a control the story is not about to tap. */
async function assertCentreIsItsOwn(screen: Screen, selector: string): Promise<void> {
  const box = await screen.box(selector);
  const hit = await screen.page.evaluate(({ px, py, sel }) => {
    const at = document.elementFromPoint(px, py);
    const want = document.querySelector(sel);
    return {
      own: !!(at && want && (want === at || want.contains(at))),
      tag: at ? at.tagName.toLowerCase() : null,
      cls: at ? at.getAttribute('class') : null,
    };
  }, { px: box.x + box.width / 2, py: box.y + box.height / 2, sel: selector });
  expect(
    hit.own,
    `a tap at the middle of ${selector} would land on ${hit.tag ?? '(nothing)'}`
      + `${hit.cls ? `.${hit.cls.split(/\s+/).join('.')}` : ''}`,
  ).toBe(true);
}

/** Fails if two controls overlap, or sit close enough that one thumb covers
 *  both.
 *
 *  Overlap is the plain failure. The second half is the one that matters on a
 *  card offering two different ways to answer: two controls whose *centres*
 *  are less than a finger apart are aimed at with the same gesture, so the
 *  operator picking one is as likely to send the other — and the two routes
 *  here send different things (a label the harness wrote, versus words the
 *  operator wrote). `FINGER` rather than a number invented for this
 *  assertion: the distance a tap has to be wrong by before it lands somewhere
 *  else is the size of the target, which is what that constant already
 *  states. */
function assertApart(
  a: { x: number; y: number; width: number; height: number }, aName: string,
  b: { x: number; y: number; width: number; height: number }, bName: string,
): void {
  const overlaps = a.x < b.x + b.width && b.x < a.x + a.width
    && a.y < b.y + b.height && b.y < a.y + a.height;
  expect(overlaps, `${aName} and ${bName} overlap`).toBe(false);
  const dx = (a.x + a.width / 2) - (b.x + b.width / 2);
  const dy = (a.y + a.height / 2) - (b.y + b.height / 2);
  expect(
    Math.hypot(dx, dy),
    `${aName} and ${bName} are closer than one finger apart, centre to centre`,
  ).toBeGreaterThanOrEqual(FINGER);
}

/** Opens a resident running the default (Claude) harness fixture, on its
 *  session screen and ready to be spoken to.
 *
 *  `stack.startResident` is what this shape needs and `launchCodex` above is
 *  not: a Codex question carries whatever the fixture's own JSON says, while
 *  an `AskUserQuestion` is projected by the control plane, which marks every
 *  question `is_other` — and that projection is what puts a field beside the
 *  options. */
async function openClaudeResident(
  stack: { startResident(name: string): Promise<string> }, screen: Screen, name: string,
): Promise<string> {
  const modelId = await stack.startResident(name);
  await screen.open();
  await screen.tap(name);
  await screen.waitForSelector('[data-chat]', 30_000);
  return modelId;
}

runIf('a card that can be tapped or typed into offers both without crowding either', async () => {
  await deviceStory('question-options-and-field', async (stack, screen) => {
    await openClaudeResident(stack, screen, 'optioned');

    const card = '[data-approval="walkthrough-req-2"]';
    await say(screen, 'ask-a-question');
    await screen.waitForSelector(card, 30_000);

    const tabs = `${card} [data-option-key="0:Tabs"]`;
    const spaces = `${card} [data-option-key="0:Spaces"]`;
    const field = `${card} input[data-answer-text="0"]`;
    const send = `${card} [data-answer]`;

    // Each waited for separately: a card that arrives drawing its options and
    // no field is a different defect from one that draws no controls at all,
    // and it is precisely the defect this round closed. Both would read as
    // "the card is there" to a single wait on the card itself.
    await screen.waitForSelector(spaces);
    await screen.waitForSelector(field);
    await screen.waitForSelector(send);

    /** Everything this story measures, at whatever width the page is now.
     *  Run twice — once at this layer's own metrics and once reflowed
     *  narrower — because a card that fits at one width and not at another is
     *  the ordinary way this breaks on a phone. */
    const measure = async (where: string): Promise<number> => {
      // Taken before the assertions, so a failure still leaves a picture of
      // what was being looked at.
      await screen.shot(`options-and-field-${where}`);
      await screen.assertNoOverflow();

      // Per control, by selector on this card — never "the screen passes".
      // `assertTargets` would not measure the field at all if it were not an
      // `input`, and a story that asserted nothing about it by name would
      // have passed for free.
      for (const sel of [tabs, spaces, field, send]) {
        await bringIntoView(screen, sel);
        await assertFingerTarget(screen, sel);
        await assertCentreIsItsOwn(screen, sel);
      }

      // The question and both option labels are readable rather than merely
      // present: glyphs that escape their own box leave that box exactly where
      // it was, so no assertion above can see it.
      await screen.assertTextInsideItsBox(`${card} .approval-ask`);
      await screen.assertTextInsideItsBox(`${card} .approval-option`);

      // The two ways to answer, measured against each other in one read. A
      // tap on an option sends that label immediately; Send sends what was
      // typed. They are different answers to the same question, so a thumb
      // aimed at one must not reach the other.
      const [rTabs, rSpaces, rField, rSend] = await rects(screen, [tabs, spaces, field, send]);
      assertApart(rTabs!, 'the Tabs option', rSend!, 'Send');
      assertApart(rSpaces!, 'the Spaces option', rSend!, 'Send');
      // The field is between them, and belongs to neither: it must not sit on
      // top of an option or of the Send under it.
      expect(rField!.y, 'the field is drawn above the options it belongs beside')
        .toBeGreaterThanOrEqual(Math.max(rTabs!.y, rSpaces!.y));
      expect(rSend!.y, 'Send is drawn above the field it sends')
        .toBeGreaterThanOrEqual(rField!.y + rField!.height - 0.5);

      const fontPx = Number.parseFloat(await screen.computed(field, 'font-size'));
      expect(fontPx, `the answer field zooms the page at ${where}`)
        .toBeGreaterThanOrEqual(NO_ZOOM_FONT);
      return fontPx;
    };

    const wide = await measure('414');
    await screen.resize(NARROW_WIDTH, NARROW_HEIGHT);
    const narrow = await measure('375');
    // The type does not shrink with the phone: 16px is a threshold iOS acts
    // on, not a proportion, so a font sized in a relative unit could pass at
    // one width and zoom the page at another.
    expect(narrow, 'the field is typed the same size on a narrower phone').toBeCloseTo(wide, 1);

    // Present, sized, apart — and not inert. The typed route is the one this
    // story exists for: on a card whose options already answer on the tap, a
    // Send that does nothing would satisfy every measurement above.
    const ANSWER = 'neither; let the formatter decide';
    await screen.type(field, ANSWER);
    await screen.page.locator(send).first().tap();

    // The harness's own account of what reached its stdin, not the phone's
    // account of what it sent. `fake-harness.sh` prints this for every control
    // response it is handed.
    await screen.waitForText('decision-was-deny', 30_000);
    const said = await screen.text();
    expect(said, 'the typed words are what reached the harness').toContain(ANSWER);
    // The label nobody tapped did not travel. A card whose Send sent the first
    // option instead would pass every geometric assertion above.
    expect(said).not.toContain('approval channel: Tabs');

    await screen.waitForSelector('[data-approval-resolved="walkthrough-req-2"]', 30_000);
    await screen.assertNoOverflow();
    await screen.shot('options-and-field-answered');
  });
}, 300_000);

runIf('three questions and the note box under them fit the phone, and the note fits the trace', async () => {
  await deviceStory('question-note-box', async (stack, screen) => {
    await openClaudeResident(stack, screen, 'trio');

    const card = '[data-approval="walkthrough-req-6"]';
    await say(screen, 'ask-three-questions');
    await screen.waitForSelector(card, 30_000);

    const note = `${card} input[data-answer-note]`;
    const send = `${card} [data-answer]`;
    const lastOn = `${card} [data-option-key="2:On"]`;
    const lastOff = `${card} [data-option-key="2:Off"]`;

    await screen.waitForSelector(note);
    await screen.waitForSelector(send);
    await screen.waitForSelector(lastOff);

    // Three really were asked, which is the condition the box is drawn on at
    // all — a card of one draws a field beside its own question instead, and a
    // story that met one would be measuring the shape above under this name.
    expect(await screen.page.locator(`${card} .approval-ask`).count()).toBe(3);
    expect(await screen.page.locator(note).count()).toBe(1);
    // And no field per question: every question here offers options, so
    // `takesTyped` draws none, and one appearing would mean an answer could be
    // typed into a slot that cannot say which question it belongs to.
    expect(await screen.page.locator(`${card} input[data-answer-text]`).count()).toBe(0);

    const measure = async (where: string): Promise<void> => {
      await screen.shot(`note-box-${where}`);
      await screen.assertNoOverflow();

      for (const sel of [lastOn, lastOff, note, send]) {
        await bringIntoView(screen, sel);
        await assertFingerTarget(screen, sel);
        await assertCentreIsItsOwn(screen, sel);
      }

      // The label above the box is the only thing on the card saying what the
      // box is for, so it being readable is part of the box working.
      await screen.assertTextInsideItsBox(`${card} .approval-note .eyebrow`);
      await screen.assertTextInsideItsBox(`${card} .approval-ask`);

      // The shape the card is drawn in: the box belongs to the card as a
      // whole, which is what standing below every question is what says. A box
      // that has been pushed up beside the last question's options, or is
      // overlapping them, says something else — and the operator reads the
      // layout, not the source.
      const [rOn, rOff, rNote, rSend] = await rects(screen, [lastOn, lastOff, note, send]);
      expect(rNote!.y, 'the note box has been pushed up among the last question\'s options')
        .toBeGreaterThanOrEqual(Math.max(rOn!.y + rOn!.height, rOff!.y + rOff!.height) - 0.5);
      assertApart(rOn!, 'the last question\'s On option', rNote!, 'the note box');
      assertApart(rOff!, 'the last question\'s Off option', rNote!, 'the note box');
      assertApart(rNote!, 'the note box', rSend!, 'Send');
      expect(rSend!.y, 'Send is drawn above the note box it sends')
        .toBeGreaterThanOrEqual(rNote!.y + rNote!.height - 0.5);

      const fontPx = Number.parseFloat(await screen.computed(note, 'font-size'));
      expect(fontPx, `the note box zooms the page at ${where}`)
        .toBeGreaterThanOrEqual(NO_ZOOM_FONT);
    };

    await measure('414');
    await screen.resize(NARROW_WIDTH, NARROW_HEIGHT);
    await measure('375');

    // Answered the way an operator would: two of the three tapped, the third
    // left alone, and the thing the options could not say written in the box.
    // Long enough to wrap over several lines at 375px — a note is prose, and
    // the resolution row draws it as prose.
    const NOTE = 'after the freeze, and tell me before you run the migration '
      + 'so I can take a snapshot of the volume first';
    await bringIntoView(screen, `${card} [data-option-key="0:Postgres"]`);
    await screen.page.locator(`${card} [data-option-key="0:Postgres"]`).first().tap();
    await bringIntoView(screen, `${card} [data-option-key="1:Later"]`);
    await screen.page.locator(`${card} [data-option-key="1:Later"]`).first().tap();
    await bringIntoView(screen, note);
    await screen.type(note, NOTE);
    await bringIntoView(screen, send);
    await screen.page.locator(send).first().tap();

    // The harness's own account again, and then the note inside it: a decision
    // that reached the harness carrying no note at all and one whose note
    // arrived wrong are two different failures, and waiting on the first alone
    // reads a screen whose second half had not been written yet.
    await screen.waitForText('decision-was-deny', 30_000);
    await screen.waitForText(NOTE, 30_000);

    // The resolution row, which is what the operator is left reading. The note
    // is a second line under the answer — the one place a sentence someone
    // typed is rendered in a bubble of its own, and text escaping a bubble
    // moves no box and so passes every containment check but this one.
    const resolved = '[data-approval-resolved="walkthrough-req-6"]';
    await screen.waitForSelector(resolved, 30_000);
    const noteLine = `${resolved} [data-resolved-note]`;
    await screen.waitForSelector(noteLine);
    // The whole row rather than the note alone, so the picture a person opens
    // shows the two lines together — which is the thing being asserted, and a
    // shot of the note by itself cannot show it.
    await bringIntoView(screen, resolved);
    await bringIntoView(screen, noteLine);
    await screen.shot('note-box-resolved');

    await screen.assertNoOverflow();
    await screen.assertTextInsideItsBox(noteLine);
    await screen.assertTextInsideItsBox(`${resolved} .tbubble`);

    const [rAnswer, rNote] = await rects(screen, [
      `${resolved} .tbubble:not([data-resolved-note])`, noteLine,
    ]);
    // Under the answer, not folded into it or beside it: the note is about the
    // request as a whole, and reading it as more of the answer to a question is
    // exactly the misfiling its own field on the wire exists to prevent.
    expect(rNote!.y, 'the note is drawn under the answer, on its own line')
      .toBeGreaterThanOrEqual(rAnswer!.y + rAnswer!.height - 0.5);
    // It wrapped rather than running on: a single line here at this width
    // would mean the sentence is being laid out wider than the phone and only
    // clipped, which `assertTextInsideItsBox` above reads and this states.
    expect(rNote!.height, 'the note wrapped onto more than one line')
      .toBeGreaterThan(rAnswer!.height);

    const said = await screen.text();
    expect(said, 'the note is in the trace as a note').toContain(`note: ${NOTE}`);
  });
}, 300_000);

// Measure question-card targets, width and computed font size in WebKit
// at iPhone metrics against the walkthrough daemon/resident stack. The
// walkthrough checks that typed answers reach Codex. jsdom cannot check layout,
// and a zero-height disclosure control previously passed its tests.
// The `check:targets` gate measures one hand-made screen in Chromium at 390px,
// without a server or scrolling. Measure the cards against the stack in WebKit too.
// Measure both plain and secret cards, including the secret card's extra note.
// Require at least 16px field text: iOS zooms smaller focused fields and can
// leave the page zoomed after blur, affecting the next tap. Computed size
// includes both stylesheet and inline rules. Answer through the measured
// controls and wait for harness acknowledgement to detect inert controls too.
// A pass is `confirmed in simulator (WebKit, iPhone metrics)`, not
// `confirmed on device`. Safe-area insets, Web Push, the real iOS keyboard
// and its effect on card placement are outside this harness. See `README.md`.
import { test, expect, afterEach } from 'vitest';
import { deviceStory, deviceReady, teardownLiveDeviceStory, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';

// A timeout can leave `deviceStory` suspended before its `finally` runs.
// This hook stops the daemons and residents in that case. See `live` in `screen.ts`.
afterEach(async () => {
  await teardownLiveDeviceStory();
});

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

const FINGER = 44;

// Smaller field text causes iOS to zoom on focus and remain zoomed after blur.
const NO_ZOOM_FONT = 16;

// A 44px target may still be unreachable outside the viewport. Measure both
// size and position against the current page viewport, not nominal device metrics.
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

// Launch through the picker to select Codex. The `Stack.startResident` helper
// always uses the default harness, which cannot ask a question without options.
// Require a reply before returning: a launch is acknowledged when the unit
// starts, before shim registration. Chat sent in that interval is refused
// without queuing, so retry until an echo establishes readiness.
async function launchCodex(screen: Screen, folder: string): Promise<void> {
  await screen.waitForSelector('[data-new-resident]');
  await screen.page.locator('[data-new-resident]').first().tap();
  // The picker has no launch controls until the first directory listing returns.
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

// Exercise the real composer and Send slider, including pointer capture.
async function say(screen: Screen, text: string): Promise<void> {
  await screen.type('.composer .field textarea', text);
  await screen.slide('[data-send]');
}

async function cardIds(screen: Screen): Promise<string[]> {
  return screen.page.$$eval(
    '[data-approval]',
    (nodes) => nodes.map((n) => n.getAttribute('data-approval') ?? ''),
  );
}

// Measure both card shapes: the extra secret-field note can change layout
// and push controls outside the viewport.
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

  // Distinguish a missing card from a card rendered without its controls.
  await screen.waitForSelector(field);
  await screen.waitForSelector(send);
  // The conversation follows its newest message, the card included, once the
  // card is drawn. Measure the card there, not on the way.
  await screen.waitForNewest();

  // Capture before assertions so a failure retains a screenshot.
  await screen.shot(shot);

  if (!secret) {
    // The title and the time share the first line, and the preview takes the
    // line below, whole.
    const row = `[data-approval="${id}"] .toolrow`;
    const [title, when, preview] = [`${row} .toolname`, `${row} .approval-when`, `${row} .toolline`];
    const [t, w, p] = [await screen.box(title), await screen.box(when), await screen.box(preview)];
    expect(t.height, 'the title is one line').toBeLessThan(24);
    expect(w.y, 'the time is on the title line').toBeLessThan(t.y + t.height);
    expect(p.y, 'the preview is on the line below the title').toBeGreaterThanOrEqual(t.y + t.height - 0.5);
    expect(await screen.page.locator(preview).first().innerText())
      .toMatch(/^: What should the release note say\?/);
  }

  await screen.assertNoOverflow();
  await assertFingerTarget(screen, field);
  await assertFingerTarget(screen, send);
  const fontPx = Number.parseFloat(await screen.computed(field, 'font-size'));
  expect(fontPx, 'the answer field is large enough not to zoom the page')
    .toBeGreaterThanOrEqual(NO_ZOOM_FONT);

  if (secret) {
    // Measure the secret note before resolution removes the controls. Text can
    // paint outside an otherwise contained box, so check text containment too.
    const note = `[data-approval="${id}"] [data-answer-secret]`;
    expect(await screen.text())
      .toContain('Hidden, and not saved in the conversation.');
    await screen.assertTextInsideItsBox(note);
    // Check the rendered input type rather than the renderer's intended field type.
    expect(await screen.page.locator(field).first().getAttribute('type')).toBe('password');
  }

  // Resolution removes the field and Send, so measure their heights before answering.
  const fieldHeight = (await screen.box(field)).height;
  const sendHeight = (await screen.box(send)).height;

  // Geometry alone cannot detect inert controls. Type, tap and wait for the
  // harness to acknowledge the answer.
  if (!secret) {
    // The folded card: the same title and preview, closed.
    await screen.page.locator(`[data-approval="${id}"] summary`).first().tap();
    await screen.shot(`${shot}-folded`);
    await screen.page.locator(`[data-approval="${id}"] summary`).first().tap();
  }

  await screen.type(field, answer);
  await screen.page.locator(send).first().tap();
  await screen.waitForText(acknowledgement, 30_000);

  return { id, fieldHeight, sendHeight, fontPx };
}

runIf('a question with nothing to tap is answerable with a thumb, in both of its shapes', async () => {
  await deviceStory('question-card', async (_stack, screen) => {
    await screen.open();
    await launchCodex(screen, 'codex-question');

    // The context line starts 14px in, as the rest of the header does.
    const contextX = await screen.page.evaluate(() => {
      const line = document.querySelector('[data-session-context]')!;
      const range = document.createRange();
      range.selectNodeContents(line);
      return range.getClientRects()[0]!.left;
    });
    expect(contextX, 'the context line text starts 14px from the left').toBeCloseTo(14, 0);

    const plain = await askAndMeasure(
      screen, 'ask-text', 'ship it, but hold the announcement',
      'text-answer-was:', 'question-card-plain', false,
    );

    // Answer the plain card before opening the secret card so this measurement
    // covers one open card rather than two stacked cards.
    const secret = await askAndMeasure(
      screen, 'ask-secret', 'sk-device-4Kd8p1Nw',
      'secret-answer-received', 'question-card-secret', true,
    );

    expect(secret.fieldHeight, 'the secret field is the size the plain one is')
      .toBeCloseTo(plain.fieldHeight, 1);
    expect(secret.fontPx, 'the secret field is the size the plain one is')
      .toBeCloseTo(plain.fontPx, 1);
    expect(secret.sendHeight, 'the secret Send is the size the plain one is')
      .toBeCloseTo(plain.sendHeight, 1);

    // Assert no overflow after both cards resolve. The card measurements cover
    // only each card's own box.
    await screen.assertNoOverflow();
    await screen.shot('question-card-answered');

    // The walkthrough checks secret withholding in the trace store. Check here
    // that the displayed outcome also contains no secret.
    expect(await screen.text()).not.toContain('sk-device-4Kd8p1Nw');
  });
}, 300_000);

// Claude `AskUserQuestion` cards mark each question `is_other`. One question
// therefore offers both immediate option taps and a typed answer. Multiple
// questions share one note field instead. Measure target separation to avoid
// confusing the two answer routes. Bring controls below the fold into view
// and check that the resolved note wraps beneath the answer.
// Measure at 414px and again after reflow to 375px, narrower than the 390px
// Chromium `check:targets` wrapper. A pass is simulator evidence only, without
// real keyboard or safe-area coverage.

// Cover narrow iPhone layouts at 375px, below the 390px used by `check:targets`.
const NARROW_WIDTH = 375;
const NARROW_HEIGHT = 667;

// Read related rectangles in one page call at one scroll position. Separate
// `box()` calls can straddle a scroll or render and report an overlap that
// never existed.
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

// The three-question card is taller than the viewport. Require controls below
// the fold to be scrollable into view before measuring them. Programmatic
// scrolling checks their resulting geometry, not reachability by thumb drag.
// See `Screen.scrollBy` for the gesture limitations.
async function bringIntoView(screen: Screen, selector: string): Promise<void> {
  await screen.page.locator(selector).first().scrollIntoViewIfNeeded({ timeout: 10_000 });
  // Allow a scheduled render that raced with scrolling to finish before measurement.
  await screen.nextFrame();
}

// Size and viewport position cannot detect an overlay intercepting a tap.
// Use `elementFromPoint`, as `Screen.tap` does, even for controls not tapped here.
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

// Require non-overlapping controls with centres at least `FINGER` apart.
// An option tap immediately sends the harness's label, while Send submits
// the operator's words. Closely spaced targets risk sending the wrong answer.
// Use the target size as the minimum centre distance because a target-width
// error in tap position can select the other answer route.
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

// Use the Claude fixture to exercise projection of `AskUserQuestion` into
// `is_other` questions, which adds the typed field beside options. The Codex
// fixture supplies its question JSON directly and would not check that projection.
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

    // A card can render options but omit the field. Wait for each required
    // control independently rather than accepting the card alone.
    await screen.waitForSelector(spaces);
    await screen.waitForSelector(field);
    await screen.waitForSelector(send);

    // Measure before and after narrowing the viewport to check reflow.
    const measure = async (where: string): Promise<number> => {
      // Capture before assertions so a failure retains a screenshot.
      await screen.shot(`options-and-field-${where}`);
      await screen.assertNoOverflow();

      // Name every required target. A field rendered without an `input` element
      // would be missed by `assertTargets`' selectors.
      for (const sel of [tabs, spaces, field, send]) {
        await bringIntoView(screen, sel);
        await assertFingerTarget(screen, sel);
        await assertCentreIsItsOwn(screen, sel);
      }

      // Text can paint outside a correctly positioned box. Check glyph containment too.
      await screen.assertTextInsideItsBox(`${card} .approval-ask`);
      await screen.assertTextInsideItsBox(`${card} .approval-option`);

      // Compare both answer routes in one geometry read. An option tap sends its
      // label immediately, while Send submits typed text, so the targets must stay apart.
      const [rTabs, rSpaces, rField, rSend] = await rects(screen, [tabs, spaces, field, send]);
      assertApart(rTabs!, 'the Tabs option', rSend!, 'Send');
      assertApart(rSpaces!, 'the Spaces option', rSend!, 'Send');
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
    // The iOS zoom threshold is an absolute 16px, so relative font sizing could
    // pass at one width and trigger zoom after reflow.
    expect(narrow, 'the field is typed the same size on a narrower phone').toBeCloseTo(wide, 1);

    // Exercise typed submission: an inert Send could pass every geometry check
    // even while option taps worked.
    const ANSWER = 'neither; let the formatter decide';
    await screen.type(field, ANSWER);
    await screen.page.locator(send).first().tap();

    // The fixture reports control responses received on stdin. Check that report,
    // not merely the app's sent state.
    await screen.waitForText('decision-was-deny', 30_000);
    const said = await screen.text();
    expect(said, 'the typed words are what reached the harness').toContain(ANSWER);
    // Geometry checks would not catch Send submitting the first option instead of typed text.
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

    // Require three questions so this exercises the shared note field rather
    // than the single-question typed-answer layout.
    expect(await screen.page.locator(`${card} .approval-ask`).count()).toBe(3);
    expect(await screen.page.locator(note).count()).toBe(1);
    // Optioned questions in a multi-question card must not gain individual typed
    // fields: those fields could not identify which question their text answers.
    expect(await screen.page.locator(`${card} input[data-answer-text]`).count()).toBe(0);

    const measure = async (where: string): Promise<void> => {
      await screen.shot(`note-box-${where}`);
      await screen.assertNoOverflow();

      for (const sel of [lastOn, lastOff, note, send]) {
        await bringIntoView(screen, sel);
        await assertFingerTarget(screen, sel);
        await assertCentreIsItsOwn(screen, sel);
      }

      // The label explains what the shared note field is for and must remain readable.
      await screen.assertTextInsideItsBox(`${card} .approval-note .eyebrow`);
      await screen.assertTextInsideItsBox(`${card} .approval-ask`);

      // Place the shared note beneath every question so its layout conveys that
      // it applies to the whole card, rather than only the last question.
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

    // Leave one question unselected and add prose long enough to wrap at 375px
    // to exercise both partial answers and multi-line note rendering.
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

    // Wait for both the fixture's decision report and the note. The decision
    // can render before the note, so its arrival alone is not sufficient.
    await screen.waitForText('decision-was-deny', 30_000);
    await screen.waitForText(NOTE, 30_000);

    // Check the note beneath the resolved answer. Text escaping its bubble
    // need not change any element rectangle.
    const resolved = '[data-approval-resolved="walkthrough-req-6"]';
    await screen.waitForSelector(resolved, 30_000);
    const noteLine = `${resolved} [data-resolved-note]`;
    await screen.waitForSelector(noteLine);
    // Capture both answer and note to make their relative placement inspectable.
    await bringIntoView(screen, resolved);
    await bringIntoView(screen, noteLine);
    await screen.shot('note-box-resolved');

    await screen.assertNoOverflow();
    await screen.assertTextInsideItsBox(noteLine);
    await screen.assertTextInsideItsBox(`${resolved} .tbubble`);

    const [rAnswer, rNote] = await rects(screen, [
      `${resolved} .tbubble:not([data-resolved-note])`, noteLine,
    ]);
    // The note applies to the whole request. Render it on its own line beneath
    // the answer so it cannot be mistaken for another answer to one question.
    expect(rNote!.y, 'the note is drawn under the answer, on its own line')
      .toBeGreaterThanOrEqual(rAnswer!.y + rAnswer!.height - 0.5);
    // Require multiple lines: a clipped line laid out wider than the phone
    // would otherwise look like a contained bubble.
    expect(rNote!.height, 'the note wrapped onto more than one line')
      .toBeGreaterThan(rAnswer!.height);

    const said = await screen.text();
    expect(said, 'the note is in the trace as a note').toContain(`Note: ${NOTE}`);
  });
}, 300_000);

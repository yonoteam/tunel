// Root commands must be approvable by entering the registered deploy-key PIN.
// Measure root-card pointer capture, touch targets, the 16px PIN font, and
// containment of long commands with escaped bidi overrides in WebKit at
// iPhone metrics. Check that the fake updater verifies and accepts approval.
// A pass is `confirmed in simulator (WebKit, iPhone metrics)`, never
// `confirmed on device`.
import { test, expect, afterEach } from 'vitest';
import { deviceStory, deviceReady, teardownLiveDeviceStory, ACTION_TIMEOUT, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';

afterEach(async () => {
  await teardownLiveDeviceStory();
});

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

// Root approval uses the deploy key and PIN. Enrol through Settings and
// return to the landing before the card appears.
async function enrolDeployKey(screen: Screen, pin: string): Promise<void> {
  await screen.waitForSelector('[data-open-settings]');
  await screen.page.locator('[data-open-settings]').first().tap();
  await screen.waitForSelector('[data-deploy-enroll-toggle]');
  await screen.page.getByText('Set up deploy key').first().scrollIntoViewIfNeeded();
  await screen.tap('Set up deploy key');
  await screen.waitForSelector('[data-deploy-enroll-pin]');
  await screen.type('[data-deploy-enroll-pin]', pin);
  await screen.type('[data-deploy-enroll-pin2]', pin);
  await screen.page.getByText('Create key').first().scrollIntoViewIfNeeded();
  await screen.tap('Create key');
  await screen.waitForSelector('[data-deploy-enroll-fp-value]', ACTION_TIMEOUT);
  await screen.page.locator('[data-settings-back]').first().tap();
  await screen.waitForSelector('[data-open-settings]');
}

runIf('the root card is approved with the slide and the deploy PIN at iPhone metrics', async () => {
  await deviceStory('root-card-approve', async (stack, screen) => {
    await screen.open();
    await enrolDeployKey(screen, '4242');

    const argv = [
      '/usr/bin/apt-get', 'install', '-y',
      'a-very-long-package-name-without-any-break-in-it-at-all-0123456789', 'sh', '-c', 'echo a\u202eb',
    ];
    const { requestId } = await stack.stageRootCard({ argv, cwd: '/home/op/Programs/a folder with spaces/x' });
    await screen.waitForSelector(`[data-root-card="${requestId}"]`);
    await screen.assertNoOverflow();
    await screen.assertTextInsideItsBox('[data-root-command]');
    await screen.assertTextInsideItsBox('[data-root-cwd]');
    expect(await screen.page.locator('[data-root-command]').first().innerText()).toContain('"echo a\\u202eb"');
    expect(await screen.page.locator('[data-root-title]').first().innerText()).toBe('A resident asks to run as root');

    const decline = await screen.box('[data-root-decline] [data-slider-knob]');
    expect(decline.height, 'the decline knob is a finger target').toBeGreaterThanOrEqual(44);
    const knob = await screen.box('[data-root-slide] [data-slider-knob]');
    expect(knob.height, 'the root slide knob is a finger target').toBeGreaterThanOrEqual(44);
    expect(knob.width, 'the root slide knob is a finger target').toBeGreaterThanOrEqual(44);
    await screen.shot('root-card');

    // The document-level fallback can hide failed pointer capture. Observe the
    // capture call directly, as on the deploy card.
    await screen.page.evaluate(() => {
      const proto = HTMLElement.prototype as unknown as { setPointerCapture: (id: number) => void };
      const orig = proto.setPointerCapture;
      (window as unknown as { __captureCalls: number[] }).__captureCalls = [];
      proto.setPointerCapture = function (this: HTMLElement, id: number) {
        orig.call(this, id);
        (window as unknown as { __captureCalls: number[] }).__captureCalls.push(id);
      };
    });
    await screen.slide('[data-root-slide]');
    const captureCalls = await screen.page.evaluate(
      () => (window as unknown as { __captureCalls: number[] }).__captureCalls,
    );
    expect(captureCalls.length, 'the root slide took real pointer capture').toBeGreaterThan(0);

    await screen.waitForSelector('[data-root-pin]:not([disabled])');
    const pin = await screen.box('[data-root-pin]');
    expect(pin.height, 'the PIN field is a finger target').toBeGreaterThanOrEqual(44);
    expect(parseFloat(await screen.computed('[data-root-pin]', 'font-size')), 'the PIN field must not zoom iOS')
      .toBeGreaterThanOrEqual(16);
    await screen.type('[data-root-pin]', '4242');
    await screen.shot('root-card-armed');
    const go = await screen.box('[data-root-submit]');
    expect(go.height, 'the confirm arrow is a finger target').toBeGreaterThanOrEqual(44);
    await screen.page.touchscreen.tap(go.x + go.width / 2, go.y + go.height / 2);

    await screen.waitForSelector('[data-root-result="ran"]', 30_000);
    expect(await screen.text()).toContain('Ran as root. Exit status 0.');
    expect(await stack.rootResponses()).toEqual([
      expect.objectContaining({ request_id: requestId, decision: 'approve', verified: true }),
    ]);
    await screen.assertNoOverflow();
    await screen.shot('root-card-ran');
  });
}, 90_000);

// On a phone, sliding deploy and root cards to the right sometimes returned the
// slider to the left without advancing to PIN entry. A completed slide must advance.
// A slow slide through landing redraws
// was measured to preserve the knob and capture and to arm, so a redraw does
// not explain the reported failure. Unlike Send and Stop, these cards sit in
// the landing's scrolling body. A container pan cancels the pointer and resets the knob.
// WebKit cannot synthesize a finger drag, so check cancellation of touch
// defaults on the knob as the pan-prevention mechanism. This is simulator
// evidence for the mechanism, not a phone gesture measurement.
runIf('the deploy and root slides hold the touch on a landing that scrolls, and arm through redraws', async () => {
  await deviceStory('approve-slides-on-a-scrolling-landing', async (stack, screen) => {
    for (const name of ['alpha', 'beta', 'gamma']) await stack.startResident(name);
    const { requestId: deployId } = await stack.stageDeployCard({ claimed_summary: 'a build to approve' });
    await stack.waitForUpdateFrame(
      (f) => f.type === 'deploy_card' && (f.body as { request_id?: string })?.request_id === deployId,
    );
    const { requestId: rootId } = await stack.stageRootCard({ argv: ['/usr/bin/true'], cwd: '/' });
    await screen.open();
    await screen.waitForSelector(`[data-deploy-request="${deployId}"]`);
    await screen.waitForSelector(`[data-root-card="${rootId}"]`);

    // Require the card container to overflow: cancelling touch defaults in a
    // non-scrollable landing would not exercise the reported condition.
    const scrolls = await screen.page.evaluate(() => {
      const body = document.querySelector('[data-home-shell] > .screen-body')!;
      return body.scrollHeight > body.clientHeight;
    });
    expect(scrolls, 'the landing scrolls under the two cards').toBe(true);

    for (const [sel, pick] of [['[data-deploy-slide]', 'deploy'], ['[data-root-slide]', 'root']] as const) {
      await screen.page.locator(sel).first().scrollIntoViewIfNeeded();
      const knob = await screen.box(`${sel} [data-slider-knob]`);
      expect(knob.height, `the ${pick} knob is a finger target`).toBeGreaterThanOrEqual(44);
      expect(knob.width, `the ${pick} knob is a finger target`).toBeGreaterThanOrEqual(44);

      const held = await screen.page.evaluate((s) => {
        const k = document.querySelector(`${s} [data-slider-knob]`) as HTMLElement;
        const label = document.querySelector(`${s} .slider-label`) as HTMLElement;
        const make = (type: string): Event => (typeof TouchEvent === 'function'
          ? new TouchEvent(type, { bubbles: true, cancelable: true })
          : new Event(type, { bubbles: true, cancelable: true }));
        const out: Record<string, boolean> = {};
        for (const type of ['touchstart', 'touchmove']) {
          const onKnob = make(type); k.dispatchEvent(onKnob); out[`knob ${type}`] = onKnob.defaultPrevented;
          const onLabel = make(type); label.dispatchEvent(onLabel); out[`label ${type}`] = onLabel.defaultPrevented;
        }
        return out;
      }, sel);
      expect(held, `${pick}: the knob keeps the touch, the label leaves it to the page`).toEqual({
        'knob touchstart': true, 'knob touchmove': true, 'label touchstart': false, 'label touchmove': false,
      });

      // Trigger a landing redraw during the slide and require knob identity
      // to remain stable.
      await screen.page.evaluate((s) => {
        (window as unknown as { __knob: Element | null }).__knob = document.querySelector(`${s} [data-slider-knob]`);
      }, sel);
      const track = await screen.box(sel);
      const y = knob.y + knob.height / 2;
      await screen.page.mouse.move(knob.x + knob.width / 2, y);
      await screen.page.mouse.down();
      const id = await stack.startResident(`${pick}-during`);
      await screen.page.mouse.move(track.x + track.width / 2, y, { steps: 10 });
      // The new resident row signals that the landing redrew during the slide.
      await screen.page.waitForSelector(`[data-resident="${id}"]`, { state: 'attached', timeout: ACTION_TIMEOUT });
      await screen.page.mouse.move(track.x + track.width - 8, y + 3, { steps: 10 });
      const same = await screen.page.evaluate((s) => (window as unknown as { __knob: Element | null }).__knob
        === document.querySelector(`${s} [data-slider-knob]`), sel);
      expect(same, `${pick}: the knob was not rebuilt during the slide`).toBe(true);
      await screen.page.mouse.up();
      await screen.waitForSelector(`${sel.replace('slide', 'pin')}:not([disabled])`);
    }
  });
}, 120_000);

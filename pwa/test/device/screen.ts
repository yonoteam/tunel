// The phone half of a device story: the real app, in real WebKit, at real
// iPhone metrics, driven the way a finger drives it.
//
// The jsdom `Phone` next door is not superseded by this. It is fast, it runs
// in `npm test`, and it asserts that things are wired. What it cannot do is
// measure: jsdom reports zero for every geometric measurement and implements
// neither PointerEvent nor setPointerCapture. Every defect the operator has
// found on the device fell through exactly that hole.
import { webkit, devices, type Browser, type BrowserContext, type Page, type Locator } from 'playwright';
import { existsSync, mkdirSync } from 'node:fs';
import path from 'node:path';
import { startStack, binariesBuilt, until, type Stack, type StackOptions } from '../walkthrough/server.js';

const REPO = path.resolve(__dirname, '../../..');
const DIST = path.resolve(REPO, 'pwa', 'dist', 'app.js');
const OUT = path.resolve(REPO, process.env.TUNEL_DEVICE_OUTPUT_ROOT ?? 'tmp/device');

/** The one place a device model is named. The CLI line printed for a
 *  hand-poke session is generated from this same constant, because a gate
 *  and an operator disagreeing about the viewport is the exact divergence
 *  this layer exists to remove. */
export const IPHONE = 'iPhone 11';

/** Every action gets a bound. A browser call that hangs reads as "the gate
 *  has not been run", which has already cost this project a stage. Exported
 *  so a story waiting on its own page content (`stories.test.ts`) shares this
 *  one number rather than carrying a second bound that could drift from it. */
export const ACTION_TIMEOUT = 15_000;

/** Looser than `ACTION_TIMEOUT` on purpose: this bounds spawning a whole
 *  WebKit process, which does real work an in-page action does not —
 *  unpacking and starting a browser binary — and is slower than anything a
 *  page action waits on. Left as its own constant rather than reusing
 *  `ACTION_TIMEOUT` so a launch that is merely slow does not get lost inside
 *  a bound sized for something else. */
const LAUNCH_TIMEOUT = 30_000;

/** Drawn frames `scrollTop` must stay unchanged for before a scroll is read
 *  as over: well past a keyboard-scroll animation's own frames and the
 *  wheel's own quiet period. Counted in frames, so a page that draws nothing
 *  for a while (a loaded machine) is never read as at rest mid-turn, as two
 *  equal readings a fixed time apart can be. `waitForScrollSettle` and the
 *  launch-wheel snap story both read rest by it. */
export const SETTLE_STILL_FRAMES = 30;
/** The most frames a scroll is given to come to rest. */
export const SETTLE_LIMIT_FRAMES = 600;

/** WebKit is downloaded into the Playwright cache by
 *  `npx playwright install webkit` and is not a package dependency, so its
 *  absence is a skip rather than a failure — the same shape as the debug
 *  binaries. */
function webkitInstalled(): boolean {
  try { return existsSync(webkit.executablePath()); } catch { return false; }
}

export function deviceReady(): boolean {
  return binariesBuilt && existsSync(DIST) && webkitInstalled();
}

/** A safe, human-readable name for an element — `tag#id.class`, id and class
 *  both optional — built from attributes already extracted in-browser.
 *
 *  Takes the raw strings rather than an `Element`: a function handed to
 *  `page.evaluate` runs inside the browser and cannot close over a Node-side
 *  helper, so `tap()` and `assertNoOverflow()` below each still call
 *  `getAttribute` themselves, in-browser, and only the formatting — this
 *  function — is shared rather than written three times.
 *
 *  `getAttribute('class')` is what each caller passes, never `.className`:
 *  on an SVG element `.className` is an `SVGAnimatedString`, not a string,
 *  and stringifies to `[object SVGAnimatedString]` rather than the class
 *  list — a trap that already fired once, in an offender line this function
 *  now produces instead. */
function describeElement(tag: string, id: string | null, cls: string | null): string {
  const idPart = id ? `#${id}` : '';
  const clsPart = cls ? `.${cls.trim().replace(/\s+/g, '.')}` : '';
  return `${tag}${idPart}${clsPart}`;
}

export class Screen {
  private browser: Browser | null = null;
  private context: BrowserContext | null = null;
  private pageRef: Page | null = null;
  /** Everything the page has logged since it was opened, oldest first.
   *
   *  Collected from the moment the page exists rather than from the moment a
   *  story asks, because what a story usually wants to know is that something
   *  did **not** log — and a listener installed after the fact cannot tell a
   *  message that was never emitted from one that was emitted before anybody
   *  was listening. Survives a reload: the listener is on the page, and a
   *  reload is the same page navigating.
   *
   *  Kept across the whole story rather than drained on read, so two reads
   *  cannot each see half of it. */
  private readonly console: string[] = [];

  constructor(
    private readonly stack: Stack,
    private readonly storyName: string,
    private readonly initScript?: (arg?: never) => void,
    private readonly initScriptArg?: unknown,
    private readonly device: string = IPHONE,
  ) {}

  get page(): Page {
    if (!this.pageRef) throw new Error('the screen is not open yet — call open() first');
    return this.pageRef;
  }

  private get dir(): string {
    const d = path.join(OUT, this.storyName);
    mkdirSync(d, { recursive: true });
    return d;
  }

  /** Opens the app the way the operator's phone does, and returns once the
   *  first screen has rendered.
   *
   *  Pairing needs no fixture: with no saved state the app reads a `#pair=`
   *  fragment and enrols on load, so one navigation produces a genuinely
   *  enrolled device against a genuinely running server. */
  async open(opts: { unpaired?: boolean; standalone?: boolean } = {}): Promise<void> {
    // If this launch itself times out, `this.browser` is never assigned, so
    // `close()` below has nothing to close and cannot reach whatever process
    // Playwright partially started. That window is not covered here —
    // cleanup for it falls to Playwright's own process-exit net, the same
    // one that already reaps a browser whose Node process died mid-test.
    // Mesa keeps compiled shaders in ~/.cache, which is read-only inside a
    // resident; without a writable cache every WebKit process compiles them
    // again on its rendering threads, and the first screen needing a new kind
    // of drawing stalled ~1.2 s idle and seconds under load. Persisted under
    // the checkout's ignored tmp/ so only the first run after an engine or
    // driver update pays.
    this.browser = await webkit.launch({
      headless: process.env.SIM_HEADED !== '1',
      timeout: LAUNCH_TIMEOUT,
      env: { ...process.env, MESA_SHADER_CACHE_DIR: path.resolve(REPO, 'tmp', 'webkit-shader-cache') },
    });
    this.context = await this.browser.newContext({
      ...devices[this.device],
      // Each stack provisions its own certificate authority into its own
      // scratch directory. The certificate genuinely matches the origin
      // being dialled — it is untrusted, not wrong.
      ignoreHTTPSErrors: true,
    });
    // The argument is serialized beside the script; a serialized function
    // closes over nothing, so this is the only way to configure it.
    if (this.initScript) {
      await this.context.addInitScript(this.initScript as (arg: unknown) => void, this.initScriptArg);
    }
    // The seam that makes this page count as the app opened from the Home
    // Screen: the pairing screen reads iOS's own `navigator.standalone`, and
    // WebKit on Linux has no Home Screen to open from. `standalone: false`
    // leaves it alone, which is a Safari tab.
    if (opts.unpaired && opts.standalone !== false) {
      await this.context.addInitScript(() => {
        Object.defineProperty(navigator, 'standalone', { value: true, configurable: true });
      });
    }
    this.context.setDefaultTimeout(ACTION_TIMEOUT);
    // Traces, not headed mode, are how the operator reviews what ran:
    // watching live requires them present at the moment of the run, which is
    // the cost this whole layer exists to remove. A trace is scrubbed
    // afterwards and records the steps nobody was watching.
    await this.context.tracing.start({ screenshots: true, snapshots: true, sources: true });
    this.pageRef = await this.context.newPage();
    // Before the first navigation, so a story asking what the page logged is
    // asking about the whole of its life. A page that ran a script it should
    // not have runs it on load.
    this.pageRef.on('console', (msg) => { this.console.push(msg.text()); });
    // `unpaired` loads the bare origin, as a device does the first time it is
    // opened from the Home Screen, and returns on the pairing screen itself.
    if (opts.unpaired) {
      await this.pageRef.goto(this.stack.httpsUrl, { timeout: ACTION_TIMEOUT });
      await this.pageRef.waitForSelector('[data-pairing]', { timeout: ACTION_TIMEOUT });
      return;
    }
    await this.pageRef.goto(this.stack.pairUrl(), { timeout: ACTION_TIMEOUT });
    // Pairing performs a real Noise handshake against a real server, so the
    // first screen is not up on load. Waiting for the paste box to go is the
    // signal that enrolment succeeded rather than merely started.
    await this.pageRef.waitForSelector('textarea', { state: 'detached', timeout: ACTION_TIMEOUT });
    // Pairing also clears the one-use bundle from the URL. In WebKit that
    // hash navigation can still be in flight after the pairing screen has
    // disappeared, and an immediate explicit reload is then interrupted by
    // the older navigation. Do not return an enrolled screen until that
    // browser-observable cleanup has landed.
    await this.pageRef.waitForURL((url) => !url.hash.includes('pair='), { timeout: ACTION_TIMEOUT });
  }

  /** A list row's visible text is deliberately not the click target: `.main`
   *  carries `pointer-events:none` so the whole row is one stretched hit
   *  target (`.rowhit`, `pwa/public/app.css`) without nesting a button
   *  inside a button. A real finger tapping the text still opens the row —
   *  the browser's own hit-testing resolves the point to `.rowhit`
   *  regardless of what's painted on top of it — but a locator-level
   *  `.tap()` refuses to proceed, because its actionability check requires
   *  the *located* element itself to be the one that receives the event,
   *  which `.main`'s text never will be. Dispatching at the text's
   *  coordinate with `touchscreen.tap` sidesteps that check the same way a
   *  real touch does: no target element is asked to receive anything, the
   *  point is, and the engine decides who gets it.
   *
   *  That trade gives up a real safety property, not for free: a locator's
   *  `.tap()` is exactly the thing standing between "a control is present,
   *  wired, and inert" and a green test elsewhere in this project, and a bare
   *  coordinate tap has no equivalent — it accepts whatever is topmost at the
   *  point, so a tap silently swallowed by a stuck overlay or a toast would
   *  read as success. The check below restores a weaker but real version of
   *  it: not "this must be the located element" (the constraint that hung
   *  against `.rowhit`), but "something tappable is actually there". A tap
   *  that would land on inert chrome throws and names what it actually hit,
   *  rather than dispatching into it and letting the caller read a screen
   *  that never changed as a pass. */
  async tap(text: string): Promise<void> {
    const locator = this.page.getByText(text, { exact: false }).first();
    // `open()` only waits for pairing to finish, not for the control
    // channel's first frame (the model list) to arrive — the same race
    // `cold-open` in stories.test.ts documents at its own call site. Waiting
    // here, rather than in every story that taps a row right after opening,
    // fixes the race once instead of leaving it for each caller to remember.
    // The wait and the measure go through `settledBox` as one operation: the
    // frames that end that same race each schedule a rerender that rebuilds
    // the very row being tapped, which is exactly when a separate
    // wait-then-measure reads its box off a node that no longer exists.
    const box = await this.settledBox(locator, text, true);
    const x = box.x + box.width / 2;
    const y = box.y + box.height / 2;

    const hit = await this.page.evaluate(({ px, py }) => {
      const el = document.elementFromPoint(px, py);
      if (!el) return { interactive: false, tag: null, id: null, cls: null };
      const interactive = el.closest('button, a[href], [role="button"], [tabindex], input, summary, [data-tap]');
      return {
        interactive: !!interactive,
        tag: el.tagName.toLowerCase(),
        id: el.getAttribute('id'),
        cls: el.getAttribute('class'),
      };
    }, { px: x, py: y });

    if (!hit.interactive) {
      const description = hit.tag === null ? '(nothing at that point)' : describeElement(hit.tag, hit.id, hit.cls);
      throw new Error(
        `tap('${text}') would land on ${description} at (${Math.round(x)}, ${Math.round(y)}) — nothing interactive is there`,
      );
    }
    await this.page.touchscreen.tap(x, y);
  }

  async type(selector: string, value: string): Promise<void> {
    await this.page.locator(selector).first().fill(value);
  }

  /** The measurement jsdom cannot make. */
  async box(selector: string): Promise<{ x: number; y: number; width: number; height: number }> {
    return this.settledBox(this.page.locator(selector).first(), selector, false);
  }

  /** Resolves a locator and measures its box as one operation, re-asked as a
   *  whole when a rerender lands between the two halves.
   *
   *  `Locator.boundingBox` is two protocol round trips — resolve the selector
   *  to an element handle, then measure that handle — and the answer for a
   *  handle whose node was detached in between is `null`, indistinguishable
   *  from an element that was never rendered. The app makes that collision
   *  routine rather than exotic: every non-heartbeat control frame schedules
   *  a rerender, and the session list rebuilds its rows from scratch
   *  (`renderModelList`, pwa/src/views/list.ts), so the node a locator just
   *  resolved is gone the moment a frame lands in the gap. Measured, not
   *  inferred: against a page rebuilding one row every 30 ms, a single-shot
   *  waitFor-then-boundingBox came back null 34 times in 300 on an otherwise
   *  idle machine, and re-asking under the same deadline recovered every one.
   *  Under `make check`, where a dozen prior gates stretch both the
   *  post-pairing frame burst and the gap between the round trips, that torn
   *  read was the device gate's standing flake — always this one error, only
   *  under concurrent load, never reproducible alone
   *  (measured on 21 August 2026).
   *
   *  Re-asking the *whole* resolve+measure is the same loop Playwright's own
   *  actionability checks run for `.click()`/`.tap()` — "element is not
   *  attached, retrying" — which `tap()` above gave up when it moved to
   *  coordinate taps for `.rowhit`'s sake. Nothing is loosened by restoring
   *  it: the deadline is the one `ACTION_TIMEOUT` every action already
   *  carries, so an element that is genuinely absent, hidden, or boxless
   *  still fails, with the same error as before. `requireVisible` is
   *  `tap()`'s existing visibility wait folded into the loop; `box()` keeps
   *  its narrower attached-only semantics, so a zero-size element still
   *  returns its zero-size box for a story to assert on rather than being
   *  waited on until the deadline. */
  private async settledBox(
    locator: Locator,
    what: string,
    requireVisible: boolean,
  ): Promise<{ x: number; y: number; width: number; height: number }> {
    const deadline = Date.now() + ACTION_TIMEOUT;
    for (;;) {
      const remaining = Math.max(1, deadline - Date.now());
      if (requireVisible) await locator.waitFor({ state: 'visible', timeout: remaining });
      const box = await locator.boundingBox({ timeout: Math.max(1, deadline - Date.now()) });
      if (box) return box;
      // Another attempt needs room for two round trips, or the last one dies
      // mid-resolve as Playwright's own "Timeout 1ms exceeded" instead of
      // this layer's named error. The floor spends nothing extra: the budget
      // is still `deadline`, only the final message is decided here.
      if (deadline - Date.now() < 250) throw new Error(`${what} has no box — it is not rendered`);
      // Null with the resolve having just succeeded: the node was replaced
      // between the two round trips. Ask again from the top once the page has
      // drawn another frame — the render that replaced it has then finished,
      // and the protocol is not hammered while it does.
      await this.nextFrame();
    }
  }

  /** The element's own scroll offset. Zero in jsdom, which is exactly why this
   *  lives here and not in the walkthrough. */
  async scrollTop(selector: string): Promise<number> {
    return this.page.$eval(selector, (el) => (el as HTMLElement).scrollTop);
  }

  /** A real scroll of a real element, measured the way `scrollTop` above is.
   *
   *  Not a wheel: Playwright's own WebKit backend refuses one on a mobile
   *  context — `mouse.wheel` throws "Mouse wheel is not supported in mobile
   *  WebKit" whenever `isMobile` is set, which `devices['iPhone 11']` always
   *  is here. And not a touch drag either: WebKit's remote protocol gives
   *  Playwright no touch-move primitive to synthesize one with — its
   *  `touchscreen` exposes only `tap`. A focused, keyboard-driven scroll is
   *  the one gesture left that WebKit still turns into genuine native
   *  scrolling under real iPhone emulation: the browser's own scroll
   *  handling moves `scrollTop`, not a script writing to it. `tabindex` is
   *  added only if the element does not already carry one, and removed again
   *  after — the container is not normally in the tab order, and leaving it
   *  there would be a side effect of measuring it. Whatever held focus
   *  before this ran gets it back afterward — a page-side reference kept
   *  alive across the whole call rather than round-tripped through Node, so
   *  the actual previous element is restored, not merely something blurred
   *  and left to the page's default — or is blurred if nothing held it, for
   *  the same reason: a caller measuring a redraw right after a scroll must
   *  see the page's own focus state, not one this method left behind.
   *
   *  The return value waits for the scroll to actually stop moving
   *  (`waitForScrollSettle` below) rather than reading it a fixed delay
   *  after the last key press. WebKit *animates* an arrow-key scroll instead
   *  of jumping straight to the pressed-to position, so a single read too
   *  soon after the last press catches it mid-animation, still short of
   *  where the keys actually sent it — measured directly: focusing and
   *  blurring this same element with no key presses at all produces no
   *  movement whatsoever, ruling out the focus/blur cycle itself as a
   *  source of drift, while raising a fixed post-press wait long enough to
   *  outlast the animation makes a second, later read agree with the first.
   *  A caller that read this method's result immediately after the presses
   *  used to see a number the animation had not finished writing to.
   *
   *  A pass here is real evidence of one thing only: that the container is
   *  scrollable and that scrolling it moves `scrollTop`. It is not evidence
   *  that a thumb can scroll it. The keyboard is not a gesture, so nothing
   *  reachable only through a gesture is exercised by this method — in
   *  particular, an in-flight *touch* scroll that a mid-gesture rebuild
   *  strands has no gesture here to strand, and the document-wide
   *  `touchstart` listener at `app.ts:117` is never dispatched. A defect
   *  that only shows up on a real touch drag needs a different probe than
   *  this one; this one only rules out the non-gesture-shaped causes. */
  async scrollBy(selector: string, dy: number): Promise<number> {
    const hadTabindex = await this.page.$eval(selector, (el) => el.hasAttribute('tabindex'));
    await this.page.evaluate(
      ({ sel, addTabindex }) => {
        const el = document.querySelector(sel) as HTMLElement;
        (window as unknown as { __prevFocus: HTMLElement | null }).__prevFocus =
          document.activeElement === document.body ? null : (document.activeElement as HTMLElement);
        if (addTabindex) el.setAttribute('tabindex', '-1');
        el.focus();
      },
      { sel: selector, addTabindex: !hadTabindex },
    );
    try {
      const presses = Math.max(1, Math.round(Math.abs(dy) / 40));
      for (let i = 0; i < presses; i++) {
        await this.page.keyboard.press(dy >= 0 ? 'ArrowDown' : 'ArrowUp');
      }
      return await this.waitForScrollSettle(selector);
    } finally {
      await this.page.evaluate(
        ({ sel, removeTabindex }) => {
          const el = document.querySelector(sel) as HTMLElement;
          if (removeTabindex) el.removeAttribute('tabindex');
          const prev = (window as unknown as { __prevFocus: HTMLElement | null }).__prevFocus;
          if (prev) prev.focus(); else el.blur();
          delete (window as unknown as { __prevFocus?: HTMLElement | null }).__prevFocus;
        },
        { sel: selector, removeTabindex: !hadTabindex },
      );
    }
  }

  /** Resolves with `scrollTop` once it has stayed the same for
   *  `SETTLE_STILL_FRAMES` drawn frames in a row, rather than trusting a
   *  single read a fixed delay after the triggering key presses (see
   *  `scrollBy`'s own doc comment for why that reads a WebKit keyboard-scroll
   *  animation mid-flight). Counted in frames the page draws, not in time:
   *  two equal reads a fixed time apart were measured agreeing mid-movement
   *  on a loaded machine, where the page draws nothing for a while and the
   *  animation with it. Bounded by `SETTLE_LIMIT_FRAMES`, so a container that
   *  genuinely never stops moving (it shouldn't) returns its last reading
   *  rather than hanging the story that called this. */
  async waitForScrollSettle(selector: string): Promise<number> {
    return this.page.evaluate(({ sel, still, limit }) => new Promise<number>((resolve) => {
      const el = document.querySelector(sel) as HTMLElement;
      let last = el.scrollTop;
      let unchanged = 0;
      let frames = 0;
      const step = (): void => {
        frames += 1;
        const now = el.scrollTop;
        unchanged = now === last ? unchanged + 1 : 0;
        last = now;
        if (unchanged >= still || frames >= limit) { resolve(now); return; }
        requestAnimationFrame(step);
      };
      requestAnimationFrame(step);
    }), { sel: selector, still: SETTLE_STILL_FRAMES, limit: SETTLE_LIMIT_FRAMES });
  }

  /** How many child nodes were added or removed under `selector` while
   *  `during` ran. A view that appends one row per record scores 1; one that
   *  calls replaceChildren() scores the length of the trace. */
  async countRebuilds(selector: string, during: () => Promise<void>): Promise<number> {
    await this.page.$eval(selector, (el) => {
      (window as never as { __rebuilds: number }).__rebuilds = 0;
      const o = new MutationObserver((records) => {
        for (const r of records) {
          (window as never as { __rebuilds: number }).__rebuilds +=
            r.addedNodes.length + r.removedNodes.length;
        }
      });
      o.observe(el, { childList: true, subtree: false });
      (window as never as { __obs: MutationObserver }).__obs = o;
    });
    await during();
    return this.page.evaluate(() => {
      (window as never as { __obs: MutationObserver }).__obs.disconnect();
      return (window as never as { __rebuilds: number }).__rebuilds;
    });
  }

  /** Polls the screen's own text until it contains `text`, or throws once
   *  `timeoutMs` passes — the same shape as `Phone.until` in the walkthrough
   *  (`pwa/test/walkthrough/phone.ts`), but reading real rendered text rather
   *  than jsdom's. A story waiting on a record landing should wait on this
   *  rather than polling `text()` by hand. */
  async waitForText(text: string, timeoutMs: number = ACTION_TIMEOUT): Promise<void> {
    await this.waitFor(async () => (await this.text()).includes(text), `the screen to say "${text}"`, timeoutMs);
  }

  /** Polls until an element matching `selector` is on screen, or throws.
   *
   *  The counterpart to `waitForText` for anything whose identity is carried
   *  in an attribute rather than in prose. Prefer it wherever both would
   *  work: a story asserting on a sentence fails the day somebody rewords
   *  that sentence, which says nothing about whether the thing arrived — and
   *  splitting one lifecycle label onto two lines broke exactly that way
   *  once. Wording is worth asserting *as well*, in its own line, so a
   *  failure says which of the two went wrong. */
  async waitForSelector(selector: string, timeoutMs: number = ACTION_TIMEOUT): Promise<void> {
    await this.waitFor(
      () => this.page.evaluate((s) => !!document.querySelector(s), selector),
      `"${selector}" to be on screen`,
      timeoutMs,
    );
  }

  /** How many elements match, right now.
   *
   *  The counterpart to `waitForSelector` for the question it cannot ask:
   *  not "has this arrived" but "how many of these are there" — including
   *  zero, which is the whole assertion behind a screen that draws one
   *  scrolling control rather than two. A `waitForSelector` that times out
   *  says the same thing far more slowly and far less clearly.
   *
   *  Select by attribute, never by `:nth-of-type`: the reader draws a
   *  spacer for every window whose text it dropped, and a spacer is a
   *  sibling of the same tag as a window that still has text. `nth-of-type`
   *  counts tags among siblings, so it silently picks the wrong node the
   *  moment eviction has run. */
  async count(selector: string): Promise<number> {
    return await this.page.locator(selector).count();
  }

  /** Polls a caller's own predicate until it holds, under the same bound
   *  every other action here carries.
   *
   *  `waitForText` and `waitForSelector` each hard-code the question they
   *  ask; this one takes it. What it is for is a condition made of more than
   *  one reading of the page — "at least two windows are drawn", "nothing is
   *  loading any more" — where a `page.waitForFunction` would have to be
   *  written as browser-side source and could not reuse the methods on this
   *  class. Bounded by `ACTION_TIMEOUT` for the reason every method here is:
   *  a poll with no deadline reads as "the gate has not been run".
   *
   *  The walkthrough's `until` does the polling, so a daemon that has died
   *  fails the wait at once with its exit, rather than at the deadline. Every
   *  other wait on this class comes through here. */
  async waitFor(
    predicate: () => Promise<boolean>,
    what: string = 'a condition',
    timeoutMs: number = ACTION_TIMEOUT,
  ): Promise<void> {
    try {
      await until(what, predicate, timeoutMs);
    } catch (e) {
      const body = await this.text().catch((err: Error) => `(unreadable: ${err.message})`);
      // `until` words it for its own callers; here the question was asked as
      // "waiting for".
      const message = (e as Error).message.replace(`waiting until ${what}`, `waiting for ${what}`);
      throw new Error(`${message}\nthe screen reads: ${body.slice(0, 600)}`);
    }
  }

  /** Resolves once the page has drawn two more frames: the first runs every
   *  animation-frame callback already queued — the app coalesces its redraws
   *  onto one — and the second begins only after the layout and paint that
   *  followed it. What an event the page has just been handed changes is on
   *  the screen by then. */
  async nextFrame(): Promise<void> {
    await this.page.evaluate(() => new Promise<void>((resolve) => {
      requestAnimationFrame(() => requestAnimationFrame(() => resolve()));
    }));
  }

  /** The byte offset the second drawn window of the reader began at, read
   *  out of the attribute the reader stamped it with.
   *
   *  Taken from the app rather than restated in a story, because the server
   *  cuts a window by *serialized* fit and not at a round number of bytes:
   *  a story that hard-codes `WINDOW_TARGET_BYTES` as the second window's
   *  offset is asserting against arithmetic the server does not do. */
  async secondWindowOffset(): Promise<number> {
    const offsets = await this.page.$$eval(
      '[data-reader-window]',
      (nodes) => nodes.map((n) => n.getAttribute('data-reader-window')),
    );
    if (offsets.length < 2) {
      throw new Error(`the reader has drawn ${offsets.length} window(s); there is no second one to read`);
    }
    return Number(offsets[1]);
  }

  /** Carries a slide-to-confirm knob across its track with a real pointer.
   *
   *  This is the branch a phone runs and no test in this repository ran
   *  before this layer existed. jsdom implements neither PointerEvent nor
   *  setPointerCapture, so the knob there falls to its document-level
   *  fallback; here capture is taken for real. A refused capture was measured
   *  here, not assumed: forcing `setPointerCapture` to fail still passed the
   *  slide-to-stop story, because the document-level fallback picked the
   *  gesture up — which is why that fallback exists, and why a spy on capture
   *  (`stories.test.ts`), not a pass/fail on the slide alone, is what actually
   *  guards the capture path from silently regressing to it.
   *
   *  `selector` names the track. The knob carries `data-slider-knob`, and
   *  the track's travel is its width less the knob and the 4px inset at
   *  either end (`KNOB_INSET` in pwa/src/views/slider.ts). Overshooting the
   *  track's right edge is safe: the fraction is clamped to 1. */
  async slide(selector: string): Promise<void> {
    const track = await this.box(selector);
    const knob = await this.box(`${selector} [data-slider-knob]`);
    const y = knob.y + knob.height / 2;
    await this.page.mouse.move(knob.x + knob.width / 2, y);
    await this.page.mouse.down();
    // Stepped, because a single jump to the end produces one pointermove and
    // proves nothing about a gesture being tracked across the track.
    await this.page.mouse.move(track.x + track.width, y, { steps: 12 });
    await this.page.mouse.up();
  }

  /** The screen as text, for a failure message. The walkthrough prints the
   *  same thing for the same reason: an assertion that failed is far cheaper
   *  to read beside what was actually on screen. */
  async text(): Promise<string> {
    return await this.page.locator('body').innerText();
  }

  /** The resolved value of a CSS property, not the declared one. A rule in
   *  the stylesheet and an inline style can each claim a property, and only
   *  `getComputedStyle` says which one the engine actually used — which is
   *  the question `assertNoOverflow` below and the composer-font story both
   *  need answered. */
  async computed(selector: string, property: string): Promise<string> {
    return await this.page.locator(selector).first().evaluate(
      (node, prop) => getComputedStyle(node as Element).getPropertyValue(prop),
      property,
    );
  }

  /** Fails if anything on the current screen is wider than the phone.
   *
   *  Horizontal overflow is the defect class the operator has reported most
   *  often — a banner shoving a listing off screen, a folder line not
   *  fitting. It is invisible to every other gate here: jsdom measures
   *  nothing, and `check:targets` renders one hand-built screen at a time.
   *
   *  Both halves are needed. The document-level check catches a page that
   *  scrolls sideways; the per-element check names *what* is sticking out,
   *  because "the page is 40px too wide" on its own sends the next reader
   *  hunting. `data-scrolls-x` is the opt-out for an element the app
   *  deliberately scrolls sideways — a wide table or code block inside its
   *  own scroller is correct, and only the page body must never scroll —
   *  but nothing in `pwa/src/` sets it yet, so it opts out nothing today.
   *  It exists for the first such element a device story actually visits.
   *  The nearest candidate is `.crumbs`, the browse breadcrumb trail
   *  (`pwa/src/views/browse.ts`, `overflow-x:auto` in `app.css`) — no story
   *  opens the browser screen yet, so it does not carry the attribute and
   *  does not need to until one does. */
  async assertNoOverflow(): Promise<void> {
    const report = await this.page.evaluate(() => {
      const doc = document.documentElement;
      const viewport = doc.clientWidth;
      const offenders: Array<{ tag: string; id: string | null; cls: string | null; dir: 'right' | 'left'; amount: number }> = [];
      for (const node of Array.from(document.body.querySelectorAll('*'))) {
        const e = node as HTMLElement;
        if (e.closest('[data-scrolls-x]')) continue;
        const r = e.getBoundingClientRect();
        if (r.width === 0 && r.height === 0) continue;
        const tag = e.tagName.toLowerCase();
        const id = e.getAttribute('id');
        const cls = e.getAttribute('class');
        if (r.right > viewport + 0.5) {
          offenders.push({ tag, id, cls, dir: 'right', amount: Math.round(r.right - viewport) });
        }
        if (r.left < -0.5) {
          offenders.push({ tag, id, cls, dir: 'left', amount: Math.round(-r.left) });
        }
      }
      return { viewport, scrollWidth: doc.scrollWidth, offenders: offenders.slice(0, 10) };
    });

    if (report.scrollWidth > report.viewport + 0.5 || report.offenders.length > 0) {
      // The two checks can disagree in one direction: an offender sitting
      // under an ancestor with `overflow-x:hidden` still measures past the
      // viewport edge (the per-element check reads real geometry, not
      // whether it is visible), but that ancestor stops it from ever
      // widening `document.documentElement.scrollWidth`. Read alone, "the
      // screen is 414px wide in a 414px viewport: div.foo ends 20px past the
      // right edge" looks self-contradictory rather than clipped — hence the
      // note appended when scrollWidth itself is not the one complaining.
      const clippedByAncestor = report.scrollWidth <= report.viewport + 0.5 && report.offenders.length > 0;
      const offenderLines = report.offenders.map((o) =>
        `${describeElement(o.tag, o.id, o.cls)} ${o.dir === 'right' ? 'ends' : 'starts'} ${o.amount}px past the ${o.dir} edge`,
      );
      throw new Error(
        `the screen is ${report.scrollWidth}px wide in a ${report.viewport}px viewport:\n  ` +
        (offenderLines.join('\n  ') || '(no single element is over — check a margin or a fixed width on a container)') +
        (clippedByAncestor
          ? '\n  (scrollWidth itself reports no overflow — an ancestor with overflow-x:hidden is likely clipping the element(s) above; they are still misaligned and worth fixing)'
          : ''),
      );
    }
  }

  /** Fails if the text inside `selector` is painted outside the box that is
   *  supposed to contain it.
   *
   *  Distinct from [`assertNoOverflow`], and neither subsumes the other. That
   *  one asks whether an *element* sticks out of the viewport, which it reads
   *  from `getBoundingClientRect`. Glyphs that escape their own box do not
   *  move that box: the bubble stays 92% of the screen wide and inside the
   *  viewport while the text runs off the right of the phone. Every gate in
   *  this repository passed on exactly that, and the screenshot the story
   *  itself wrote showed it plainly.
   *
   *  A `Range` over the element's contents is what reads the painted extent:
   *  its client rects are the line boxes the engine actually laid out, so a
   *  line that was never given a break opportunity reports its true width
   *  rather than the width it was allotted.
   *
   *  The comparison is against the *content* edge, not the border box. A
   *  bubble with 13px of right padding whose text reaches its border has
   *  already lost a character to the rounded corner, and reporting that as
   *  contained is how a fix gets called complete while the last glyph is
   *  still unreadable. */
  async assertTextInsideItsBox(selector: string): Promise<void> {
    const report = await this.page.evaluate((sel) => {
      const worst: Array<{ cls: string | null; over: number; box: number; text: number; sample: string }> = [];
      for (const node of Array.from(document.querySelectorAll(sel))) {
        const e = node as HTMLElement;
        const box = e.getBoundingClientRect();
        if (box.width === 0 && box.height === 0) continue;
        const style = getComputedStyle(e);
        const inset = parseFloat(style.paddingRight || '0') + parseFloat(style.borderRightWidth || '0');
        const limit = box.right - inset;
        const range = document.createRange();
        range.selectNodeContents(e);
        let furthest = -Infinity;
        for (const r of Array.from(range.getClientRects())) {
          if (r.width === 0 && r.height === 0) continue;
          if (r.right > furthest) furthest = r.right;
        }
        range.detach();
        if (furthest > limit + 0.5) {
          worst.push({
            cls: e.getAttribute('class'),
            over: Math.round(furthest - limit),
            box: Math.round(limit),
            text: Math.round(furthest),
            sample: (e.textContent ?? '').trim().slice(0, 24),
          });
        }
      }
      return { viewport: document.documentElement.clientWidth, worst: worst.slice(0, 5) };
    }, selector);

    if (report.worst.length > 0) {
      const lines = report.worst.map(
        (w) =>
          `${w.cls ? `.${w.cls.split(/\s+/).join('.')}` : selector} paints text to x=${w.text} but its content edge is x=${w.box} — ` +
          `${w.over}px of "${w.sample}…" is outside its own box`,
      );
      throw new Error(
        `text escapes its container in a ${report.viewport}px viewport:\n  ${lines.join('\n  ')}\n` +
        '  (the element box itself may be perfectly placed — this reads the painted line boxes, which is what a reader sees)',
      );
    }
  }

  /** An iOS keyboard, as far as a page can tell one arrived — both things it
   *  does, not just one.
   *
   *  iOS does two separate things when a field takes focus, and a fix tested
   *  against only the first has already shipped wrong once:
   *
   *  1. It shrinks the **visual** viewport by the keyboard's height and leaves
   *     the layout viewport alone. `page.setViewportSize` shrinks both, which
   *     is a different situation entirely.
   *  2. It **scrolls to reveal the focused control**, and it decides that
   *     scroll from the geometry at focus time — before the page has reacted
   *     to the resize event. It scrolls the document as far as the document
   *     can go and pans the visual viewport for the remainder, and it does not
   *     pan back when the page's own resize handling later moves the control.
   *     That pan is what carries a screen's top edge past the top of the
   *     phone; an emulation without it cannot reproduce the reported defect,
   *     measured: the previous `raiseKeyboard` shrank the height only, its
   *     story passed, and the phone showed the defect anyway.
   *
   *  Both are emulated here: the document scroll is performed for real, and
   *  the visual-viewport shrink and pan are written onto the real
   *  `visualViewport` object — the one the app's listeners are attached to —
   *  with the events iOS fires dispatched in iOS's order (`resize`, then
   *  `scroll`). Nothing in `pwa/src/` is modified or aware of it.
   *
   *  Client-coordinate arithmetic is what makes the emulation and the real
   *  thing assertable by the same numbers: on iOS and here alike, the visible
   *  region in client coordinates is `[offsetTop, offsetTop + height]` — a
   *  real document scroll is already baked into every client rect, and a
   *  visual-viewport pan never is.
   *
   *  Returns the visible region so a story asserts against what this method
   *  *did*, not against a number it hopes matches.
   *
   *  Still an emulation, and one uncertainty is documented rather than hidden:
   *  the reveal scroll here is "bottom of the focused control, plus a small
   *  margin, just above the keyboard", computed once at call time. Real iOS
   *  keeps the caret visible throughout the keyboard animation and its exact
   *  target is not specified anywhere; if it re-reveals *after* a page's
   *  resize reaction, the pan would be smaller than emulated. The operator's
   *  report — having to scroll the screen back down by hand — is evidence the
   *  pan persists, which is what is emulated. */
  async raiseKeyboard(keyboardPx: number): Promise<{ visibleTop: number; visibleBottom: number }> {
    const region = await this.page.evaluate((kb) => {
      const vv = window.visualViewport;
      if (!vv) throw new Error('this engine has no visualViewport to shrink');
      const focused = document.activeElement as HTMLElement | null;
      if (!focused || focused === document.body) {
        throw new Error('raiseKeyboard needs a focused control — iOS raises the keyboard for one');
      }
      const layoutH = document.documentElement.clientHeight;
      const newH = vv.height - kb;
      if (newH <= 0) throw new Error(`a ${kb}px keyboard leaves no viewport at all`);
      // The reveal, decided from focus-time geometry: enough scroll that the
      // control's bottom sits a little above the keyboard. Document first, as
      // far as the document goes; visual-viewport pan for the rest, capped at
      // the keyboard's height (the pan cannot exceed layoutH - newH).
      const want = Math.max(0, focused.getBoundingClientRect().bottom + 12 - newH);
      const doc = document.scrollingElement!;
      const byScroll = Math.min(want, Math.max(0, doc.scrollHeight - layoutH));
      const byPan = Math.min(want - byScroll, layoutH - newH);
      Object.defineProperty(vv, 'height', { get: () => newH, configurable: true });
      Object.defineProperty(vv, 'offsetTop', { get: () => byPan, configurable: true });
      Object.defineProperty(vv, 'pageTop', { get: () => byScroll + byPan, configurable: true });
      window.scrollTo(0, byScroll);
      vv.dispatchEvent(new Event('resize'));
      vv.dispatchEvent(new Event('scroll'));
      return { visibleTop: byPan, visibleBottom: byPan + newH };
    }, keyboardPx);
    // The app reacts inside the events dispatched above; the frame is for
    // the relayout that reaction causes.
    await this.nextFrame();
    return region;
  }

  /** The keyboard going away again: the overridden getters are removed, so the
   *  real ones answer, and the events iOS fires on dismissal are dispatched. */
  async lowerKeyboard(): Promise<void> {
    await this.page.evaluate(() => {
      const vv = window.visualViewport as unknown as object;
      delete (vv as Record<string, unknown>)['height'];
      delete (vv as Record<string, unknown>)['offsetTop'];
      delete (vv as Record<string, unknown>)['pageTop'];
      window.scrollTo(0, 0);
      window.visualViewport!.dispatchEvent(new Event('resize'));
      window.visualViewport!.dispatchEvent(new Event('scroll'));
    });
    await this.nextFrame();
  }

  /** The keyboard going away with nothing telling the page: the overridden
   *  getters are removed, so the real ones answer, and **no** event is
   *  dispatched and nothing is scrolled.
   *
   *  This is what the iOS microphone permission sheet was measured to do
   *  (confirmed in simulator, WebKit, iPhone metrics; the iOS step is
   *  inferred): it dismisses the keyboard, and no `visualViewport` event
   *  reaches the page, so a column locked to the keyboard-height viewport
   *  stays where the keyboard left it. Contrast `lowerKeyboard`, which
   *  dispatches the events an ordinary dismissal fires. */
  async dropKeyboardSilently(): Promise<void> {
    await this.page.evaluate(() => {
      const vv = window.visualViewport as unknown as Record<string, unknown>;
      delete vv['height'];
      delete vv['offsetTop'];
      delete vv['pageTop'];
    });
  }

  /** Resolves after the page has drawn `n` animation frames — for a story
   *  whose claim is about what the app does over a number of frames it names
   *  itself, such as `RELOCK_FRAMES`. */
  async frames(n: number): Promise<void> {
    await this.page.evaluate((count) => new Promise<void>((resolve) => {
      let left = count;
      const step = (): void => {
        if (left <= 0) { resolve(); return; }
        left -= 1;
        requestAnimationFrame(step);
      };
      step();
    }), n);
  }

  /** Changes the viewport, forcing the engine to lay the page out again.
   *
   *  A phone does this constantly and never on a test's schedule: the
   *  keyboard opens, the URL bar collapses, the app is resumed at a
   *  different size. Layout that is correct once and wrong after a reflow is
   *  therefore the phone's normal condition, not an edge case — and it is
   *  invisible to any story that renders once and measures once. */
  async resize(width: number, height: number): Promise<void> {
    await this.page.setViewportSize({ width, height });
    // A window's `resize` is dispatched in the frame's own update, ahead of
    // its animation-frame callbacks, so the app has reacted by the second.
    await this.nextFrame();
  }

  /** A PNG an agent opens with its own Read tool and looks at. The hairline
   *  strip that every gate passed was visible; nothing was looking.
   *
   *  `of` narrows the shot to one element's own box. That is the only way to
   *  photograph what is *inside* a frame this test process cannot read: a
   *  document sandboxed without `allow-same-origin` has an opaque origin, so
   *  neither `contentDocument` nor any script can see it, and the rendered
   *  pixels are the whole of the available evidence. Not `fullPage` when it is
   *  used — an element screenshot is the element, and the two options mean
   *  different things. */
  async shot(name: string, opts: { fullPage?: boolean; of?: string } = {}): Promise<string> {
    const file = path.join(this.dir, `${name}.png`);
    if (opts.of !== undefined) {
      await this.page.locator(opts.of).first().screenshot({ path: file });
      return file;
    }
    await this.page.screenshot({ path: file, fullPage: opts.fullPage ?? true });
    return file;
  }

  /** The text a framed document is rendering, read across the frame boundary.
   *
   *  The one thing in this class that reaches inside an `<iframe>`. It works
   *  where a DOM read cannot: `contentDocument` is `null` for a frame
   *  sandboxed without `allow-same-origin`, which is the isolation the preview
   *  feature is built on — but a frame is still a frame in the engine's own
   *  frame tree, and Playwright addresses it there rather than through the
   *  embedding document's script.
   *
   *  What it can and cannot answer. Text means an engine laid the document out,
   *  which is the question for an HTML page. It is **not** the question for a
   *  PDF: a PDF is drawn by the engine's own viewer, whose text this does not
   *  reach, so an empty answer over a PDF says nothing at all about whether it
   *  rendered. That one is a picture (`shot({ of })`) and a network record. */
  async frameText(selector: string): Promise<string> {
    return await this.page.frameLocator(selector).locator('body').innerText();
  }

  /** Waits until a framed document's own text says something, and returns it.
   *
   *  `frameText` is a single read, and a frame's `<body>` exists — empty —
   *  from the moment the element does, so a read taken the instant the `src`
   *  attribute appears is a read taken while the document is still on the
   *  wire. It returns `''`, which is also what a frame that was refused
   *  returns, and the two are worth telling apart: under a full-gate run the
   *  first is routine and in an isolated run it almost never happens, which is
   *  exactly the shape of a story that passes alone and fails in the gate.
   *
   *  The failure names the whole screen and the frame's last reading, so a
   *  document that never arrives is distinguishable from one that arrived
   *  saying something else. */
  async waitForFrameText(
    selector: string,
    text: string,
    timeoutMs: number = ACTION_TIMEOUT,
  ): Promise<string> {
    let last = '';
    try {
      await this.waitFor(async () => {
        last = await this.frameText(selector).catch(() => '');
        return last.includes(text);
      }, `the document framed at "${selector}" to say "${text}"`, timeoutMs);
    } catch (e) {
      throw new Error(`${(e as Error).message}\nthe frame last read: ${JSON.stringify(last.slice(0, 300))}`);
    }
    return last;
  }

  /** Reloads the page the way an operator relaunching a discarded web view
   *  does — a fresh document against the same origin, with IndexedDB (and so
   *  the device's enrolment) intact.
   *
   *  It does not preserve where the operator was: the app holds its navigation
   *  in memory and persists only which directory each session's explorer was
   *  last in, so a reload lands on the session list. A story that reloads is
   *  therefore asking what a *restart* costs, not re-asking the screen it was
   *  on. */
  async reload(): Promise<void> {
    await this.page.reload({ timeout: ACTION_TIMEOUT });
  }

  /** Makes a framed document be fetched a second time, over the same URL.
   *
   *  This is the reload that matters for a capability URL, and it is not
   *  `page.reload()`: a token spent by its first request leaves a blank frame,
   *  and the second GET is what shows it was not spent. Driven by writing the
   *  `src` the frame already carries back onto it — assignment refetches even
   *  when the value is unchanged, which is exactly why the view guards against
   *  doing it on every render.
   *
   *  Returns the URL that was re-fetched, so a story can say the second
   *  request was for the same token rather than for a fresh mint. */
  async refetchFrame(selector: string): Promise<string> {
    return await this.page.evaluate((sel) => {
      const f = document.querySelector(sel) as HTMLIFrameElement | null;
      if (!f) throw new Error(`no frame at ${sel}`);
      const src = f.getAttribute('src') ?? '';
      f.src = src;
      return src;
    }, selector);
  }

  /** Everything the page has logged, oldest first. See `console` above for why
   *  this is collected from the page's first instant rather than from the call
   *  that asks for it. */
  consoleMessages(): string[] {
    return [...this.console];
  }

  async close(): Promise<void> {
    try {
      await this.context?.tracing.stop({ path: path.join(this.dir, 'trace.zip') });
    } finally {
      await this.browser?.close();
      this.browser = null;
      this.context = null;
      this.pageRef = null;
    }
  }
}

/** The stack, screen, and Ctrl-C handler the running story booted, if they
 *  are still up.
 *
 *  A `finally` alone is not enough, and the walkthrough's own comment
 *  (`test/walkthrough/stories.test.ts`) explains why: when a test exceeds its
 *  timeout vitest rejects the promise and moves on while the story's async
 *  function is still parked on whatever it was awaiting, so the `finally`
 *  below never runs. On a timeout that leaks a real WebKit process *and* a
 *  real `tunneld`, `tunel-cp`, and any residents the story started — the
 *  walkthrough already paid for exactly this once, four stacks left running
 *  for four and a half hours. `deviceStory` owns all three handles and lives
 *  here rather than in the test file, so the module-level handle and its
 *  teardown live beside it; `stories.test.ts` calls `teardownLiveDeviceStory`
 *  from its own `afterEach`, which vitest runs even when the test timed out.
 *
 *  `onSigint` lives on this same handle, not registered separately by a
 *  caller, for the same reason `stack` and `screen` do: a scenario copied
 *  from `scenario-template.ts` used to register its own `process.on('SIGINT',
 *  ...)` and remove it in its own `finally` — which covers normal completion
 *  and a thrown error, but not a vitest timeout, for exactly the reason
 *  `live` itself exists (the abandoned function's `finally` may not run for
 *  a long time, or never, while a *later* scenario in the same reused worker
 *  starts holding and loses its own Ctrl-C to the stale listener). Giving the
 *  listener the same lifetime as `live` — registered where `live` is set,
 *  removed by the same function that already reaps `stack` and `screen`
 *  regardless of *why* it is reaping them — closes that door the same way the
 *  other two are closed, instead of needing a fourth net for a fourth exit. */
let live: { stack: Stack; screen: Screen; onSigint: () => void } | null = null;

/** Closes whatever `deviceStory` left running, if anything still is. Two
 *  callers: `deviceStory`'s own `finally` does the real work on the ordinary
 *  end-of-story path, which leaves `live` `null` again; `stories.test.ts`'s
 *  `afterEach` calls this too and normally finds `live` already `null`, so it
 *  is a no-op — except on a timeout, when `finally` above never ran and this
 *  call is the only teardown that happens. Matches the walkthrough's
 *  `live?.stop(); live = null;` shape.
 *
 *  Removing `onSigint` here, before either async step, is what keeps a timed-
 *  out scenario's listener from outliving it: this function runs from
 *  `afterEach` the moment vitest gives up on the timed-out test, not
 *  whenever the abandoned function eventually resumes and reaches its own
 *  `finally` (which may be much later, or, for a body that hangs on
 *  something with no bound of its own, never). */
export async function teardownLiveDeviceStory(): Promise<void> {
  if (!live) return;
  const { stack, screen, onSigint } = live;
  live = null;
  process.off('SIGINT', onSigint);
  // Process cleanup is synchronous by construction and must happen before
  // the first await. Vitest bounds an afterEach independently of the promise
  // it is awaiting: if trace export stalls, the hook is abandoned at its
  // deadline and a `finally` after `await screen.close()` is never reached.
  // That once left the updater, tunneld, control plane and resident reparented
  // to PID 1 after the test had already reported its timeout. Stop the stack
  // first; trace/browser cleanup may still report its own failure, but cannot
  // strand the product processes the hook exists to reap.
  stack.stop();
  await screen.close();
}

/** Boots a stack, opens a screen against it, and takes both down however the
 *  story ends. See `live` above for why a `try`/`finally` here is not, by
 *  itself, the whole guarantee — and for why the same is true of `onSigint`,
 *  registered here rather than by each caller.
 *
 *  Registering unconditionally, not only for a held scenario: any story
 *  interrupted by hand — not just one built to hold — leaks the same way
 *  without this, and there is no cost to carrying it always. `stack.stop()`
 *  is synchronous by construction (`spawnSync`, direct `process.kill`), the
 *  same way `killShim` in `server.ts` is, for the same reason: an `await`
 *  here would hand control back to the event loop and risk losing the race
 *  against vitest's own exit-on-SIGINT handling, which runs no cleanup of
 *  its own. `screen.close()` is deliberately skipped on this path — it is
 *  async (it writes `trace.zip`), racing it against vitest's own exit is a
 *  losing trade for a trace nobody is about to read, and an orphaned browser
 *  process falls to Playwright's own process-exit net, the same one
 *  `Screen.open()`'s own comment already relies on for a launch that times
 *  out before `this.browser` is even assigned. */
export async function deviceStory(
  name: string,
  f: (stack: Stack, screen: Screen) => Promise<void>,
  opts: StackOptions = {},
  screenOptions: { initScript?: (arg?: never) => void; initScriptArg?: unknown; device?: string } = {},
): Promise<void> {
  const stack = await startStack(name, opts);
  const screen = new Screen(stack, name, screenOptions.initScript, screenOptions.initScriptArg, screenOptions.device);
  const onSigint = () => {
    stack.stop();
    process.exit(130);
  };
  process.on('SIGINT', onSigint);
  live = { stack, screen, onSigint };
  try {
    await f(stack, screen);
  } finally {
    await teardownLiveDeviceStory();
  }
}

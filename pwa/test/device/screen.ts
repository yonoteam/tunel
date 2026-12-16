// Drive the built app in WebKit at iPhone metrics to measure geometry and
// pointer capture. The jsdom `Phone` still runs integration checks in
// `npm test`, but reports zero geometry and lacks `PointerEvent` and
// `setPointerCapture`. Keyboard scrolling here does not reproduce finger-drag
// behavior.
import { webkit, devices, type Browser, type BrowserContext, type Page, type Locator } from 'playwright';
import { existsSync, mkdirSync } from 'node:fs';
import path from 'node:path';
import { EDGE_PX } from '../../src/views/history-window.js';
import { startStack, binariesBuilt, until, DEVICE_DIST, type Stack, type StackOptions } from '../walkthrough/server.js';

const REPO = path.resolve(__dirname, '../../..');
/** Where screenshots and reports land: the checkout's kept `tmp/device/`. */
export const DEVICE_OUTPUT_ROOT = path.resolve(REPO, process.env.TUNEL_DEVICE_OUTPUT_ROOT ?? 'tmp/device');

/** Use the Home Screen app's 414×896 CSS-pixel viewport from context creation.
 * The iPhone 11 Safari preset is 715px tall. Resizing was measured to report
 * `innerHeight` 896 while the fixed scroller and screenshot remained 715px.
 * The iPhone XR preset supplies 414×896 mobile WebKit metrics from the start.
 * Its pixel scale is 3 rather than 2, which does not change CSS box sizes. */
export const HOME_SCREEN = { device: 'iPhone XR', height: 896 };

/** Use the iPhone 11 portrait keyboard height with suggestion bar. Half the
 * viewport exceeds the operator's keyboard height and tests unrealistically
 * harsh geometry. */
export const IPHONE_11_KEYBOARD = 336;

/** Generate manual browser commands from the same device constant as the
 * stories so their viewports agree. */
export const IPHONE = 'iPhone 11';

/** The timeout bounds browser actions so a hung call cannot appear to be an
 * unstarted gate.
 * Export the bound for stories waiting on their own page content to avoid
 * independent deadlines drifting. */
export const ACTION_TIMEOUT = 15_000;

/** Starting the WebKit process and preparing its binary can exceed an in-page
 * action’s bound. Keep a separate launch timeout so slow startup is not judged
 * against a page-action deadline. */
const LAUNCH_TIMEOUT = 30_000;

/** Scroll settling requires unchanged `scrollTop` across this many drawn
 * frames, beyond the keyboard animation and wheel quiet period. Equal reads
 * separated by time can occur mid-animation when a loaded page draws no frames. Share this criterion
 * between `waitForScrollSettle` and the launch-wheel snap story. */
export const SETTLE_STILL_FRAMES = 30;
/** The upper bound on scroll settling, in drawn frames. */
export const SETTLE_LIMIT_FRAMES = 600;

/** The command `npx playwright install webkit` downloads the browser outside
 * package dependencies. Missing WebKit makes `deviceReady` false, like missing
 * debug binaries. The `deviceCanRun` helper decides whether that permits a skip. */
function webkitInstalled(): boolean {
  try { return existsSync(webkit.executablePath()); } catch { return false; }
}

export function deviceReady(): boolean {
  return binariesBuilt && existsSync(path.join(DEVICE_DIST, 'app.js')) && webkitInstalled();
}

/** Every `visualViewport` getter a stub may shadow, each restored to native. */
const NATIVE_VIEWPORT = { height: null, offsetTop: null, pageTop: null, scale: null, scrollY: null };

/** Pass strings extracted inside the browser because `page.evaluate` cannot
 * capture a Node helper. The callers share only construction of the
 * `tag#id.class` description, with optional id and class.
 *
 * Read classes through `getAttribute('class')`: an SVG `.className` is an
 * `SVGAnimatedString` and would produce `[object SVGAnimatedString]` in the
 * offender report instead of the class list. */
function describeElement(tag: string, id: string | null, cls: string | null): string {
  const idPart = id ? `#${id}` : '';
  const clsPart = cls ? `.${cls.trim().replace(/\s+/g, '.')}` : '';
  return `${tag}${idPart}${clsPart}`;
}

export class Screen {
  private browser: Browser | null = null;
  private context: BrowserContext | null = null;
  private pageRef: Page | null = null;
  /** Collect logs from page creation to detect unwanted messages emitted before a
   * story reads them. The page listener persists across reloads. Keep messages
   * oldest first and never drain on read, so repeated assertions inspect the
   * complete story log. */
  private readonly console: string[] = [];

  constructor(
    private readonly stack: Stack,
    private readonly storyName: string,
    private readonly initScript?: (arg?: never) => void,
    private readonly initScriptArg?: unknown,
    private readonly device: string = IPHONE,
    private readonly trace = true,
  ) {}

  get page(): Page {
    if (!this.pageRef) throw new Error('the screen is not open yet — call open() first');
    return this.pageRef;
  }

  private get dir(): string {
    const d = path.join(DEVICE_OUTPUT_ROOT, this.storyName);
    mkdirSync(d, { recursive: true });
    return d;
  }

  /** Pair through the app’s `#pair=` enrolment flow against the real server when
   * no state is saved. Return after enrolment completes, or after the pairing
   * screen appears for an unpaired open. */
  async open(opts: {
    unpaired?: boolean; standalone?: boolean; viewport?: { width: number; height: number };
    rewriteApp?: (source: string) => string;
  } = {}): Promise<void> {
    // A launch timeout occurs before `this.browser` is assigned, so `close()`
    // cannot reach a partially started process. That case relies on Playwright’s
    // process-exit cleanup.
    //
    // Mesa’s default shader cache under `~/.cache` is read-only inside a resident.
    // Recompiling on rendering threads stalled new drawing by about 1.2s when idle
    // and seconds under load. Persist the cache in ignored checkout `tmp/` so
    // engine or driver updates require only one new compilation.
    this.browser = await webkit.launch({
      headless: process.env.SIM_HEADED !== '1',
      timeout: LAUNCH_TIMEOUT,
      env: { ...process.env, MESA_SHADER_CACHE_DIR: path.resolve(REPO, 'tmp', 'webkit-shader-cache') },
    });
    this.context = await this.browser.newContext({
      ...devices[this.device],
      ...(opts.viewport ? { viewport: opts.viewport } : {}),
      ...(opts.rewriteApp ? { serviceWorkers: 'block' as const } : {}),
      // The stack’s scratch certificate authority is untrusted by WebKit even though
      // its certificate matches the requested origin.
      ignoreHTTPSErrors: true,
    });
    const rewriteApp = opts.rewriteApp;
    if (rewriteApp) await this.context.route('**/app.js', async (route) => {
      const response = await route.fetch();
      await route.fulfill({ response, body: rewriteApp(await response.text()) });
    });
    // Serialize configuration beside the init script because the function cannot
    // capture Node variables.
    if (this.initScript) {
      await this.context.addInitScript(this.initScript as (arg: unknown) => void, this.initScriptArg);
    }
    // WebKit on Linux has no Home Screen. Set the `navigator.standalone` flag read
    // by pairing to simulate opening the installed app. Leave it unset for
    // `standalone: false` to test the tab route.
    if (opts.unpaired && opts.standalone !== false) {
      await this.context.addInitScript(() => {
        Object.defineProperty(navigator, 'standalone', { value: true, configurable: true });
      });
    }
    this.context.setDefaultTimeout(ACTION_TIMEOUT);
    // Save traces for review after the run so the operator need not watch a headed
    // browser live.
    if (this.trace) await this.context.tracing.start({ screenshots: true, snapshots: true, sources: true });
    this.pageRef = await this.context.newPage();
    // Install the log listener before navigation to capture scripts that run
    // immediately on load.
    this.pageRef.on('console', (msg) => { this.console.push(msg.text()); });
    // Opening the bare origin without a pairing fragment reproduces the first
    // unpaired Home Screen launch.
    if (opts.unpaired) {
      await this.pageRef.goto(this.stack.httpsUrl, { timeout: ACTION_TIMEOUT });
      await this.pageRef.waitForSelector('[data-pairing]', { timeout: ACTION_TIMEOUT });
      return;
    }
    await this.pageRef.goto(this.stack.pairUrl(), { timeout: ACTION_TIMEOUT });
    // The Noise handshake completes after navigation. The detached paste box
    // signals completed enrolment, rather than merely starting it.
    await this.pageRef.waitForSelector('textarea', { state: 'detached', timeout: ACTION_TIMEOUT });
    // Pairing clears the one-use bundle through hash navigation. In WebKit that
    // navigation can outlast the pairing screen and interrupt an immediate reload.
    // Wait for the cleared fragment before returning.
    await this.pageRef.waitForURL((url) => !url.hash.includes('pair='), { timeout: ACTION_TIMEOUT });
  }

  /** List text inside `.main` has `pointer-events:none`; the stretched `.rowhit`
   * button receives taps without nesting buttons (`pwa/public/app.css`). Locator
   * `.tap()` on the text would refuse because that text node cannot receive the
   * event. Coordinate `touchscreen.tap` instead uses the browser’s hit test to
   * reach `.rowhit`.
   *
   * Coordinate taps do not check that the located element receives the event. A
   * toast or overlay can intercept them. Reject points without an interactive
   * ancestor and report the hit element. This is weaker than locator
   * actionability: an interactive overlay can still receive the tap, so callers
   * must check the resulting behavior. */
  async tap(text: string): Promise<void> {
    const locator = this.page.getByText(text, { exact: false }).first();
    // Pairing can finish before the control channel’s first model-list frame. Wait
    // here for the row instead of requiring every caller to do so. Combine
    // resolution and measurement in `settledBox` because arriving frames can
    // rebuild the row between a separate wait and measurement.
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

  /** The method measures browser geometry unavailable in jsdom. */
  async box(selector: string): Promise<{ x: number; y: number; width: number; height: number }> {
    return this.settledBox(this.page.locator(selector).first(), selector, false);
  }

  /** Repeat locator resolution and measurement together when a rerender detaches
   * the resolved node. The two `Locator.boundingBox` protocol round trips can
   * otherwise return `null` for a previously present element. Control-frame
   * rerenders and landing replacement in `renderWorkspaces`
   * (`pwa/src/views/workspaces.ts`) create that race after pairing.
   *
   * Measured on 21 August 2026: rebuilding a row every 30ms made single-shot
   * wait-then-measure return null 34 times in 300 on an idle machine. Retrying
   * within the same deadline recovered all 34. Concurrent gate load stretched
   * the post-pairing burst and the protocol gap, exposing failures not
   * reproduced by an isolated story.
   *
   * Repeat the complete operation as Playwright actionability does for detached
   * elements, while retaining `ACTION_TIMEOUT`. The `requireVisible` flag
   * includes visibility for `tap`. The `box` caller requires attachment only,
   * allowing zero-size boxes to return for assertions. Absent or boxless
   * elements still fail. */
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
      // Reserve enough remaining budget for two round trips. Otherwise the last
      // resolve may throw Playwright’s “Timeout 1ms exceeded” instead of this
      // helper’s named box error. The 250ms floor adds no time beyond `deadline`.
      if (deadline - Date.now() < 250) throw new Error(`${what} has no box — it is not rendered`);
      // The resolved node may have been replaced before measurement. Wait for
      // another drawn frame before resolving again, letting the rerender finish
      // without issuing continuous protocol requests.
      await this.nextFrame();
    }
  }

  /** Read the element’s browser scroll offset, which jsdom cannot measure. */
  async scrollTop(selector: string): Promise<number> {
    return this.page.$eval(selector, (el) => (el as HTMLElement).scrollTop);
  }

  /** The method uses arrow keys for native WebKit scrolling. Mobile
   * `mouse.wheel` throws “Mouse wheel is not supported in mobile WebKit”, and
   * Playwright exposes no WebKit touch-move primitive, only touchscreen taps.
   *
   * Add `tabindex` only when absent and remove it afterwards to preserve the
   * page’s tab order. Retain the actual previously focused element in the page,
   * restore it after scrolling, or blur when no element had focus. Measurements
   * after scrolling must not inherit focus changes introduced by the helper.
   *
   * Wait for `waitForScrollSettle` because arrow scrolling animates. Direct
   * measurement found no movement from focus/blur without key presses. Waiting
   * long enough after key presses made successive readings agree. An immediate
   * reading can still be mid-animation.
   *
   * This checks that keyboard scrolling moves `scrollTop`. It does not dispatch
   * the app’s document-wide `touchstart` listener or reproduce a rebuild during
   * a finger drag. Those failures require a touch-drag probe. */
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

  /** The method counts drawn frames because equal readings separated by time
   * were observed mid-animation on a loaded page that drew no frames. Return the
   * last offset at `SETTLE_LIMIT_FRAMES` even if it has not settled, so continuous movement
   * cannot hang the story. */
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

  /** Wait for the conversation pane to be within `EDGE_PX` of its newest.
   * On expiry the error names the pane's position, its height and how far it
   * was from its end, read at the last check. */
  async waitForNewest(selector = '[data-tail]'): Promise<void> {
    let last = '(never read)';
    try {
      await this.waitFor(async () => {
        const at = await this.page.$eval(selector, (el) => ({
          top: el.scrollTop, viewport: el.clientHeight, height: el.scrollHeight,
        }));
        const fromEnd = at.height - at.top - at.viewport;
        last = `top ${at.top}, viewport ${at.viewport}, content ${at.height}, ${fromEnd}px from its end`;
        return fromEnd < EDGE_PX;
      }, `${selector} to be at its newest`);
    } catch (e) {
      throw new Error(`${(e as Error).message}\nthe pane was at: ${last}`);
    }
  }

  /** The method counts direct child additions and removals during the update.
   * Appending one row adds one node. Replacing a populated tail counts both
   * removed rows and newly added rows, exposing work proportional to the trace length. */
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

  /** The method uses the shared bounded wait for arriving rendered text, like
   * walkthrough `Phone.until` in `pwa/test/walkthrough/phone.ts`, rather than
   * duplicating polling in stories. */
  async waitForText(text: string, timeoutMs: number = ACTION_TIMEOUT): Promise<void> {
    await this.waitFor(async () => (await this.text()).includes(text), `the screen to say "${text}"`, timeoutMs);
  }

  /** Wait for DOM presence by an identity attribute when available, then assert
   * wording separately. Reworded text or a lifecycle label split over lines
   * should not turn a readiness wait into a false missing-element failure. This
   * method does not check visual visibility. */
  async waitForSelector(selector: string, timeoutMs: number = ACTION_TIMEOUT): Promise<void> {
    await this.waitFor(
      () => this.page.evaluate((s) => !!document.querySelector(s), selector),
      `"${selector}" to be on screen`,
      timeoutMs,
    );
  }

  /** The method counts directly when zero is a valid assertion, such as
   * requiring no second scroll control. A presence wait would time out instead.
   * Select reader windows by attributes: evicted-window spacers use the same tag, so
   * `:nth-of-type` can select the wrong sibling after eviction. */
  async count(selector: string): Promise<number> {
    return await this.page.locator(selector).count();
  }

  /** The method uses the walkthrough’s bounded `until` for predicates that
   * combine several Screen readings and cannot reuse Node methods inside
   * `page.waitForFunction`.
   * A daemon exit fails immediately with its status rather than waiting for the
   * deadline. The text and selector helpers delegate here. */
  async waitFor(
    predicate: () => Promise<boolean>,
    what: string = 'a condition',
    timeoutMs: number = ACTION_TIMEOUT,
  ): Promise<void> {
    try {
      await until(what, predicate, timeoutMs);
    } catch (e) {
      const body = await this.text().catch((err: Error) => `(unreadable: ${err.message})`);
      const message = (e as Error).message.replace(`waiting until ${what}`, `waiting for ${what}`);
      throw new Error(`${message}\nthe screen reads: ${body.slice(0, 600)}`);
    }
  }

  /** The first animation frame runs queued app redraws. The second begins after
   * their layout and paint, so measurements include the reaction to the
   * preceding event. */
  async nextFrame(): Promise<void> {
    await this.page.evaluate(() => new Promise<void>((resolve) => {
      requestAnimationFrame(() => requestAnimationFrame(() => resolve()));
    }));
  }

  /** Hold the app's link down, as the walkthrough's `takeLinkDown()` does, and
   * return once the app has seen it go. Requires `linkHoldInit` as the story's
   * `initScript`, which tracks the page's sockets and closes any the app opens
   * while the hold lasts, so the app's reconnect cannot succeed. The session
   * screen shows no link word, so the signal is the close event the app's
   * transport reacts to, followed by a drawn frame. */
  async takeLinkDown(): Promise<void> {
    await this.page.evaluate(() => {
      const hold = (window as unknown as { linkHold: LinkHold }).linkHold;
      hold.down = true;
      for (const rec of hold.sockets) if (rec.ws.readyState !== WebSocket.CLOSED) rec.ws.close();
    });
    await this.waitFor(
      () => this.page.evaluate(() => (window as unknown as { linkHold: LinkHold }).linkHold
        .sockets.every((rec) => rec.ws.readyState === WebSocket.CLOSED)),
      'every socket of the app to be closed',
    );
    await this.nextFrame();
  }

  /** End the hold and return once the app is live again: a socket opened after
   * the hold ended has delivered the server's handshake reply, which is what
   * moves the app's connection to live. The wait outlasts the app's backoff. */
  async restoreLink(): Promise<void> {
    const before = await this.page.evaluate(() => {
      const hold = (window as unknown as { linkHold: LinkHold }).linkHold;
      hold.down = false;
      return hold.sockets.length;
    });
    await this.waitFor(
      () => this.page.evaluate((from) => (window as unknown as { linkHold: LinkHold }).linkHold
        .sockets.slice(from).some((rec) => rec.ws.readyState === WebSocket.OPEN && rec.messages > 0), before),
      'the app to reconnect once the hold ended',
      30_000,
    );
    await this.nextFrame();
  }

  /** Read the second window’s actual byte offset because the server cuts by
   * serialized fit. Treating `WINDOW_TARGET_BYTES` as that offset would assume
   * arithmetic the server does not use. */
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

  /** The method uses real pointer events to exercise slider capture,
   * unavailable in jsdom.
   * Forcing `setPointerCapture` to fail still passed the stop-slide story
   * through the document fallback, so a capture spy is needed in addition to
   * successful sliding.
   *
   * The selector identifies the track. Travel excludes the knob width and the
   * 4px `KNOB_INSET` at each end in `pwa/src/views/slider.ts`. Overshooting the
   * right edge is safe because the fraction clamps to 1. */
  async slide(selector: string): Promise<void> {
    const track = await this.box(selector);
    const knob = await this.box(`${selector} [data-slider-knob]`);
    const y = knob.y + knob.height / 2;
    await this.page.mouse.move(knob.x + knob.width / 2, y);
    await this.page.mouse.down();
    // Use stepped moves to exercise tracking across the track rather than one
    // final `pointermove`.
    await this.page.mouse.move(track.x + track.width, y, { steps: 12 });
    await this.page.mouse.up();
  }

  /** The method returns rendered screen text for failure reports so an
   * assertion can be compared with what the browser displayed. */
  async text(): Promise<string> {
    return await this.page.locator('body').innerText();
  }

  /** Read the engine’s computed property after stylesheet and inline rules
   * compete. The composer-font checks need the resulting font size, not merely a
   * declaration. */
  async computed(selector: string, property: string): Promise<string> {
    return await this.page.locator(selector).first().evaluate(
      (node, prop) => getComputedStyle(node as Element).getPropertyValue(prop),
      property,
    );
  }

  /** Check document scroll width and individual element bounds. The first detects
   * sideways page scrolling. The second names elements whose bounding rectangles
   * extend past the viewport, even when an ancestor with `overflow-x:hidden`
   * clips them. jsdom supplies no geometry and `check:targets` only renders
   * hand-built individual screens.
   *
   * The `data-scrolls-x` attribute exempts intentional horizontal scrollers and
   * their descendants, such as wide tables or code blocks. In `pwa/src/` only
   * the editor's content sets it (`pwa/src/editor/editor.ts`), since its lines
   * do not wrap; the editor's own box is still checked. The page body must
   * still fit. The breadcrumb
   * `.crumbs` in `pwa/src/views/browse.ts` has `overflow-x:auto` in `app.css`,
   * but does not set this opt-out, so its
   * descendants remain checked. */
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
      // An ancestor with `overflow-x:hidden` can keep document scroll width within
      // the viewport while a child’s bounding rectangle extends beyond it. Explain
      // that clipping when the element check fails but document width passes.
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

  /** The method measures text line boxes separately from element containment.
   * A bubble can remain 92% of the screen width inside the viewport while its
   * unbroken text extends offscreen. That failure passed the geometry gates but was visible in
   * the saved screenshot.
   *
   * A Range over the contents reports laid-out line extents even when the
   * containing box is narrower. Compare with the content edge, excluding border
   * and padding: a bubble with 13px of right padding already obscures a final
   * glyph at its rounded border, even if the glyph is inside the border box. */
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
        // The dismissal's 44px target ends at the box edge, inside the padding,
        // by design. It is a control, not text.
        const close = e.querySelector(':scope > [data-dismiss]');
        if (close) range.setEndBefore(close);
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

  /** Emulate both keyboard effects needed to reproduce the reported iOS layout
   * failure: shrink the visual viewport while preserving the layout viewport,
   * and reveal the focused control using its geometry before the page reacts to
   * resize. The reveal scrolls the document to its limit, then pans the visual
   * viewport for the remaining distance. A height-only emulation passed while
   * the phone still showed the displaced top edge.
   *
   * Override the real `visualViewport` object used by the app’s listeners and
   * dispatch `resize` before `scroll`. Apply document scroll through the
   * browser. Client rectangles already include document scrolling, while
   * visual-viewport pan is separate, so the visible client-coordinate interval
   * is `[offsetTop, offsetTop + height]`. Return that interval for assertions
   * against the actual emulation.
   *
   * The reveal target is an approximation: place the focused control’s bottom
   * plus a small margin above the keyboard, computed once at call time. Real iOS
   * keeps the caret visible throughout the animation and may reveal again after
   * resize handling, which would reduce the pan. The operator’s need to scroll
   * the screen back down is evidence of persistent pan, not a measurement of
   * iOS’s exact reveal target. */
  async raiseKeyboard(keyboardPx: number): Promise<{ visibleTop: number; visibleBottom: number }> {
    const reveal = await this.page.evaluate((kb) => {
      const vv = window.visualViewport;
      if (!vv) throw new Error('this engine has no visualViewport to shrink');
      const focused = document.activeElement as HTMLElement | null;
      if (!focused || focused === document.body) {
        throw new Error('raiseKeyboard needs a focused control — iOS raises the keyboard for one');
      }
      const layoutH = document.documentElement.clientHeight;
      const newH = vv.height - kb;
      if (newH <= 0) throw new Error(`a ${kb}px keyboard leaves no viewport at all`);
      const want = Math.max(0, focused.getBoundingClientRect().bottom + 12 - newH);
      const doc = document.scrollingElement!;
      const byScroll = Math.min(want, Math.max(0, doc.scrollHeight - layoutH));
      const byPan = Math.min(want - byScroll, layoutH - newH);
      return { newH, byScroll, byPan };
    }, keyboardPx);
    const { newH, byScroll, byPan } = reveal;
    await this.overrideViewport(
      { height: newH, offsetTop: byPan, pageTop: byScroll + byPan },
      { scrollTo: byScroll, dispatch: ['resize', 'scroll'] },
    );
    // The app handles the dispatched events synchronously. Wait for the resulting
    // relayout before returning.
    await this.nextFrame();
    return { visibleTop: byPan, visibleBottom: byPan + newH };
  }

  /** The values the phone kept reporting after a turn back to portrait: offsetTop `px`,
   * scale untouched, then the `scroll` event. `height` is the reported visual height;
   * left out, it stays the layout height, as in the recording. Getters only: the browser's
   * own visible area and its screenshots do not move. Returns the modeled visible client rows.
   *
   * This changes what the page is told, never what the browser shows, and it displaces
   * no touch: a tap lands where the control is drawn. A story can therefore measure
   * where the app puts its controls against the returned rows, but
   * its screenshots are the layout viewport: rows 0 to `px` are a band the phone is
   * modeled not to show. `pageTop` is left alone: the recording did not measure it and
   * the lock does not read it. `lowerKeyboard` restores these getters. */
  async leaveViewportOffset(px: number, height?: number): Promise<{ visibleTop: number; visibleBottom: number }> {
    const now = await this.overrideViewport(
      { offsetTop: px, ...(height !== undefined ? { height } : {}) },
      { dispatch: ['scroll'] },
    );
    // The app handles the event synchronously. Wait for the relayout it causes.
    await this.nextFrame();
    return { visibleTop: px, visibleBottom: px + now.height };
  }

  /** Apply one recorded viewport reading: the visual viewport's `height`,
   * `offsetTop` and `scale` getters take the recorded values, 0 included,
   * and when the reading carries a `layout` the page is resized to it. The
   * getters are defined before the resize, so the browser's own resize
   * events already read the recorded values. Then `resize` and `scroll` are
   * dispatched on the visual viewport, and one frame drawn. `pageTop` is left
   * alone: a reading does not carry it.
   *
   * A reading that carries `scrollY` (a recording's `scroll_y`) also
   * shadows the window's `scrollY` getter with it, so the page reads the
   * document as scrolled by that much whatever its own `scrollTo` does, as a
   * phone scrolling the document under the page does. `dispatch` names the
   * events when not both are wanted.
   *
   * Returns the visible client rows `[offsetTop, offsetTop + height]`. A
   * reading of height 0 or less shows no band, so the layout height is
   * returned as `[0, layout height]`. `lowerKeyboard` restores the getters. */
  async applyReading(r: {
    height: number; offsetTop: number; scalePct: number; layout?: { width: number; height: number }; scrollY?: number;
  }, opts: { dispatch?: ('resize' | 'scroll')[] } = {}): Promise<{ visibleTop: number; visibleBottom: number }> {
    await this.overrideViewport({
      height: r.height, offsetTop: r.offsetTop, scale: r.scalePct / 100,
      ...(r.scrollY !== undefined ? { scrollY: r.scrollY } : {}),
    });
    if (r.layout) await this.resize(r.layout.width, r.layout.height);
    const now = await this.overrideViewport({}, { dispatch: opts.dispatch ?? ['resize', 'scroll'] });
    await this.nextFrame();
    if (r.height <= 0) return { visibleTop: 0, visibleBottom: r.layout?.height ?? now.layoutHeight };
    return { visibleTop: r.offsetTop, visibleBottom: r.offsetTop + r.height };
  }

  /** The device layer's one place for defining and restoring stubbed
   * `visualViewport` getters. Five operations call it: `raiseKeyboard`,
   * `leaveViewportOffset`, `applyReading`, `lowerKeyboard` and
   * `dropKeyboardSilently`, and stories stub only through those, except
   * where a restore must happen inside the page at a frame counted from an
   * in-page event (*a viewport that reports late is still caught*). A number shadows the native getter with a configurable
   * instance property; `null` deletes that property, restoring the native
   * one. `scrollY` is the window's getter, put back from the native one
   * kept at its first stub; the rest are the visual viewport's.
   * Then the document is scrolled when `scrollTo` is given, and the
   * named events are dispatched on the visual viewport in order. Returns the
   * visual height the page now reads and the layout viewport's height. */
  private async overrideViewport(
    values: Partial<Record<'height' | 'offsetTop' | 'pageTop' | 'scale' | 'scrollY', number | null>>,
    then: { scrollTo?: number; dispatch?: ('resize' | 'scroll')[] } = {},
  ): Promise<{ height: number; layoutHeight: number }> {
    return await this.page.evaluate(stubViewport, { values, scrollTo: then.scrollTo, dispatch: then.dispatch ?? [] });
  }

  /** Restore native viewport getters and dispatch dismissal events so the app can
   * respond to the keyboard disappearing. It also restores what
   * `leaveViewportOffset` overrides, `height` and `offsetTop`, and what
   * `applyReading` overrides, which adds `scale` and the window's `scrollY`. */
  async lowerKeyboard(): Promise<void> {
    await this.overrideViewport(NATIVE_VIEWPORT, { scrollTo: 0, dispatch: ['resize', 'scroll'] });
    await this.nextFrame();
  }

  /** Restore viewport getters without events or scrolling to reproduce a column
   * left at keyboard height. The missing-event effect was confirmed in simulator
   * (WebKit, iPhone metrics). iOS permission-sheet event behavior remains
   * inferred. The relocking fix was confirmed on device on 28 October 2026.
   * Ordinary dismissal through `lowerKeyboard` dispatches viewport events. */
  async dropKeyboardSilently(): Promise<void> {
    await this.overrideViewport(NATIVE_VIEWPORT);
  }

  /** The build id (`tunel-shell-…`) in the `sw.js` the stack serves, so a
   * replay can say which build it ran against. */
  async buildId(): Promise<string> {
    const res = await this.page.request.get(new URL('/sw.js', this.stack.httpsUrl).href);
    if (!res.ok()) throw new Error(`sw.js answered ${res.status()}`);
    const id = (await res.text()).match(/tunel-shell-[a-f0-9]+/);
    if (!id) throw new Error('the served sw.js names no tunel-shell build id');
    return id[0];
  }

  /** Wait for an explicitly named frame count, such as `RELOCK_FRAMES`, when the
   * story tests behavior over that many frames. */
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

  /** The method exercises relayout after a viewport change. Keyboard, URL-bar
   * and resume size changes can invalidate layout that passed on its first
   * render. */
  async resize(width: number, height: number): Promise<void> {
    await this.page.setViewportSize({ width, height });
    // The resize event runs before animation-frame callbacks. Wait through layout
    // and paint after the app’s reaction.
    await this.nextFrame();
  }

  /** Inspect the saved PNG as well as measurements: a blank hairline strip was
   * visible in screenshots while gates passed.
   *
   * The `of` option captures an element’s pixels, including an opaque-origin
   * sandboxed document inaccessible to embedding-page scripts. It selects an
   * element screenshot instead of a full-page screenshot. Engine-level frame
   * text can be read separately through `frameText`. */
  async shot(name: string, opts: { fullPage?: boolean; of?: string } = {}): Promise<string> {
    const file = path.join(this.dir, `${name}.png`);
    if (opts.of !== undefined) {
      await this.page.locator(opts.of).first().screenshot({ path: file });
      return file;
    }
    await this.page.screenshot({ path: file, fullPage: opts.fullPage ?? true });
    return file;
  }

  /** Playwright addresses a sandboxed iframe through the browser’s frame tree,
   * even when missing `allow-same-origin` makes `contentDocument` null to the
   * embedding page.
   *
   * Frame body text checks rendered HTML. It does not reach a native PDF viewer,
   * so an empty result cannot establish PDF rendering failure. Inspect frame
   * pixels and the network response for that case. */
  async frameText(selector: string): Promise<string> {
    return await this.page.frameLocator(selector).locator('body').innerText();
  }

  /** A frame body can exist empty while its document is still loading. Reading
   * immediately after `src` appears can return the same empty text as a refused
   * frame, particularly under full-gate load. Wait for expected text and report
   * the screen plus the last frame text to distinguish non-arrival from
   * different content. */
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

  /** Reload creates a fresh document while preserving IndexedDB enrolment.
   * Navigation is held in memory, so the app returns to the session list. Only
   * each explorer’s last directory is persisted. Callers must not expect their
   * previous screen to remain open. */
  async reload(): Promise<void> {
    await this.page.reload({ timeout: ACTION_TIMEOUT });
  }

  /** Reassign the existing frame URL to issue a second GET with the same
   * capability token. A token consumed on first use would fail this refetch.
   * Assigning `src` refetches even when unchanged, which is why the view avoids
   * doing it on every render. Return the URL to distinguish reuse from minting a
   * new token. */
  async refetchFrame(selector: string): Promise<string> {
    return await this.page.evaluate((sel) => {
      const f = document.querySelector(sel) as HTMLIFrameElement | null;
      if (!f) throw new Error(`no frame at ${sel}`);
      const src = f.getAttribute('src') ?? '';
      f.src = src;
      return src;
    }, selector);
  }

  /** Return the complete chronological log, collected from page creation and
   * retained across reloads and prior reads. */
  consoleMessages(): string[] {
    return [...this.console];
  }

  async close(): Promise<void> {
    try {
      if (this.trace) await this.context?.tracing.stop({ path: path.join(this.dir, 'trace.zip') });
    } finally {
      await this.browser?.close();
      this.browser = null;
      this.context = null;
      this.pageRef = null;
    }
  }
}

/** The variable retains stack, screen and SIGINT cleanup handles outside the
 * awaiting story.
 * Vitest timeouts reject the test while the body may never reach `finally`.
 * One such walkthrough failure left four stacks running for four and a half
 * hours. Device test files must call `teardownLiveDeviceStory` from
 * `afterEach`, which still runs on timeout.
 *
 * Tie the SIGINT listener to this same lifetime. A caller-owned listener
 * removed only in its own `finally` can remain after timeout and intercept
 * Ctrl-C intended for a later held scenario in the reused Vitest worker.
 * Central teardown removes it on completion, error or timeout. */
let live: { stack: Stack; screen: Screen; onSigint: () => void } | null = null;

/** The page side of `Screen.overrideViewport`, run in the page: each value
 * stubs a `visualViewport` getter (or the window's `scrollY`) as a
 * configurable instance property, `null` restoring the native one; then the
 * document is scrolled to `scrollTo` when given, and `dispatch` names the
 * events dispatched on the visual viewport, in order. Exported so a caller
 * that applies several readings inside one page call (the replayer's paced
 * readings) stubs them in this one way; it must then be handed to the page as
 * source text, since it is evaluated there. */
export function stubViewport({ values, scrollTo, dispatch }: {
  values: Partial<Record<'height' | 'offsetTop' | 'pageTop' | 'scale' | 'scrollY', number | null>>;
  scrollTo?: number; dispatch: ('resize' | 'scroll')[];
}): { height: number; layoutHeight: number } {
  const vv = window.visualViewport;
  if (!vv) throw new Error('this engine has no visualViewport to stub');
  // The window's own attributes sit on the window itself, not on a
  // prototype, so its native `scrollY` is kept to be put back.
  const w = window as unknown as { nativeScrollY?: PropertyDescriptor };
  for (const [name, v] of Object.entries(values)) {
    if (name === 'scrollY') {
      if (!('nativeScrollY' in w)) w.nativeScrollY = Object.getOwnPropertyDescriptor(window, 'scrollY');
      if (v !== null) Object.defineProperty(window, 'scrollY', { get: () => v, configurable: true });
      else if (w.nativeScrollY) Object.defineProperty(window, 'scrollY', w.nativeScrollY);
      else delete (window as unknown as Record<string, unknown>).scrollY;
    } else if (v === null) delete (vv as unknown as Record<string, unknown>)[name];
    else Object.defineProperty(vv, name, { get: () => v, configurable: true });
  }
  if (scrollTo !== undefined) window.scrollTo(0, scrollTo);
  for (const e of dispatch) vv.dispatchEvent(new Event(e));
  return { height: vv.height, layoutHeight: document.documentElement.clientHeight };
}

/** Both `deviceStory`’s `finally` and each test file’s `afterEach` call this
 * teardown. Normal completion clears `live`, making the second call a no-op.
 * Timeout cleanup cannot depend on the abandoned body resuming. Remove the
 * SIGINT listener before either asynchronous step so it cannot affect a later
 * scenario. */
export async function teardownLiveDeviceStory(): Promise<void> {
  if (!live) return;
  const { stack, screen, onSigint } = live;
  live = null;
  process.off('SIGINT', onSigint);
  // Stop product processes synchronously before the first await. Vitest can
  // abandon `afterEach` if trace export stalls, leaving a later `finally`
  // unreachable. That failure left the updater, tunneld, control plane and
  // resident reparented to PID 1. Browser or trace cleanup may fail after this
  // point without leaving those processes running.
  stack.stop();
  await screen.close();
}

/** The function keeps the SIGINT handler active for every story because a
 * manual interruption can leave the stack running even when the story is not
 * intentionally held.
 * It stops the stack synchronously through `spawnSync` and `process.kill`
 * before Vitest’s exit-on-SIGINT handler can end the process without cleanup.
 *
 * Skip asynchronous `screen.close` on SIGINT: exporting `trace.zip` can lose
 * that exit race. Playwright’s process-exit cleanup reaps the browser, as it
 * does when a launch times out before `Screen.open` assigns the browser
 * handle. The `live` handle and per-file `afterEach` provide the separate
 * timeout cleanup path. */
export async function deviceStory(
  name: string,
  f: (stack: Stack, screen: Screen) => Promise<void>,
  opts: StackOptions = {},
  screenOptions: { initScript?: (arg?: never) => void; initScriptArg?: unknown; device?: string; trace?: boolean } = {},
): Promise<void> {
  const stack = await startStack(name, opts);
  const screen = new Screen(stack, name, screenOptions.initScript, screenOptions.initScriptArg, screenOptions.device, screenOptions.trace);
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

/** The stack copies `process.env` into every resident it starts. */
export async function withEnv(env: Record<string, string>, f: () => Promise<void>): Promise<void> {
  const before = Object.fromEntries(Object.keys(env).map((k) => [k, process.env[k]]));
  Object.assign(process.env, env);
  try {
    await f();
  } finally {
    for (const [k, v] of Object.entries(before)) {
      if (v === undefined) delete process.env[k];
      else process.env[k] = v;
    }
  }
}

interface LinkHold { down: boolean; sockets: { ws: WebSocket; messages: number }[] }

/** Init script for a story that holds the link down (`Screen.takeLinkDown`).
 * It wraps `WebSocket` to record each socket and its received messages, and to
 * close at once any socket opened while `down` is set. */
export function linkHoldInit(): void {
  const Native = window.WebSocket;
  const hold: LinkHold = { down: false, sockets: [] };
  (window as unknown as { linkHold: LinkHold }).linkHold = hold;
  window.WebSocket = class extends Native {
    constructor(url: string | URL, protocols?: string | string[]) {
      super(url, protocols);
      const rec = { ws: this as WebSocket, messages: 0 };
      hold.sockets.push(rec);
      this.addEventListener('message', () => { rec.messages += 1; });
      if (hold.down) this.close();
    }
  };
}

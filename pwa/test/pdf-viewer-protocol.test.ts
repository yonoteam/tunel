// @vitest-environment jsdom
import { test, expect, afterEach, vi } from 'vitest';
import {
  startViewer, planPages, drawScale, pageCap, PAGE_SCREENS, MAX_CANVAS_PIXELS, DOCUMENT_OPTIONS, WORKER_SRC, MAX_ZOOM, MIN_ZOOM,
  type PdfJs, type ViewerMessage,
} from '../src/pdf-viewer/viewer.js';
import { fingersOn } from './helpers/fingers.js';

// The viewer runs in an opaque-origin frame and reports to `window.parent`.
// Here the parent is the test: messages it sends carry `source: window`
// (jsdom's top window is its own parent), and reports are collected through
// the `post` hook instead of being posted back to this window.

let restoreLayout = () => {};
afterEach(() => { document.body.replaceChildren(); restoreLayout(); restoreLayout = () => {}; });
// jsdom has no scrolling. A zoom keeps the pinch point in place with
// `scrollTo`, which jsdom only reports as not implemented.
const noScroll = (() => {}) as typeof window.scrollTo;
window.scrollTo = noScroll;

/** jsdom lays nothing out. This stands in for the viewer page's layout: the
 *  frame and device screen sizes, and pages stacked as `pdf-viewer.html`
 *  stacks them (8 px above the first and below each), at a scroll offset the
 *  test or the viewer's own `scrollTo` sets. */
function fakeLayout(o: { innerWidth: number; innerHeight: number; screen: [number, number]; dpr: number }) {
  let y = 0;
  const saved: [object, string, PropertyDescriptor | undefined][] = [];
  const own = (target: object, name: string, get: () => number) => {
    saved.push([target, name, Object.getOwnPropertyDescriptor(target, name)]);
    Object.defineProperty(target, name, { get, configurable: true });
  };
  own(window, 'innerWidth', () => o.innerWidth);
  own(window, 'innerHeight', () => o.innerHeight);
  own(window, 'devicePixelRatio', () => o.dpr);
  own(window, 'scrollY', () => y);
  own(window, 'scrollX', () => 0);
  own(window.screen, 'width', () => o.screen[0]);
  own(window.screen, 'height', () => o.screen[1]);
  window.scrollTo = ((_x: number, to: number) => { y = Math.max(0, to); }) as typeof window.scrollTo;
  const rect = HTMLElement.prototype.getBoundingClientRect;
  HTMLElement.prototype.getBoundingClientRect = function (this: HTMLElement) {
    if (!this.classList.contains('page')) return rect.call(this);
    let top = 8;
    for (const el of Array.from(this.parentElement!.children) as HTMLElement[]) {
      if (el === this) break;
      top += parseFloat(el.style.height) + 8;
    }
    const width = parseFloat(this.style.width);
    const height = parseFloat(this.style.height);
    top -= y;
    return { top, bottom: top + height, left: 8, right: 8 + width, width, height, x: 8, y: top } as DOMRect;
  };
  restoreLayout = () => {
    for (const [target, name, was] of saved.reverse()) {
      if (was) Object.defineProperty(target, name, was);
      else delete (target as Record<string, unknown>)[name];
    }
    window.scrollTo = noScroll;
    HTMLElement.prototype.getBoundingClientRect = rect;
  };
  return {
    /** Scrolls to `to` and tells the viewer, as the browser would. */
    scroll(to: number) { y = to; window.dispatchEvent(new Event('scroll')); },
    /** Changes the frame's width and tells the viewer. */
    resize(width: number) { o.innerWidth = width; window.dispatchEvent(new Event('resize')); },
  };
}

/** One drawing the fake was asked for: its page, its canvas, the viewport,
 *  and, for a held drawing, the calls that end it. */
interface Asked {
  n: number; canvas: HTMLCanvasElement; width: number; pixels: number;
  /** The page canvases installed in the document when it started, in pixels. */
  installedBefore: number;
  settled: boolean; resolve(): void; reject(): void;
}

function fakePdfjs(numPages = 2, fail = false, hold = false, size = { width: 612, height: 792 }) {
  const calls: { data: unknown; opts: Record<string, unknown> }[] = [];
  const renders: number[] = [];
  const cancels: number[] = [];
  const asked: Asked[] = [];
  // `hold` may change during a test: it is read at each drawing.
  const control = { hold };
  const outstanding = () => asked.filter((a) => !a.settled).length;
  let mostOutstanding = 0;
  const pdfjs: PdfJs = {
    GlobalWorkerOptions: { workerSrc: '' },
    getDocument(src) {
      const { data, ...opts } = src;
      calls.push({ data, opts });
      if (fail) return { promise: Promise.reject(new Error('not a pdf')) };
      return {
        promise: Promise.resolve({
          numPages,
          getPage: async (n: number) => ({
            getViewport: ({ scale }: { scale: number }) => ({ width: size.width * scale, height: size.height * scale }),
            render: ({ canvas, viewport }: { canvas: HTMLCanvasElement; viewport: { width: number; height: number } }) => {
              renders.push(n);
              const installedBefore = Array.from(document.querySelectorAll('canvas'))
                .filter((c) => c.isConnected).reduce((sum, c) => sum + c.width * c.height, 0);
              let resolve = () => {};
              let reject = () => {};
              // `hold` leaves the drawing in flight, as a slow page would be,
              // until the test ends it.
              const promise = control.hold
                ? new Promise<void>((y, no) => { resolve = y; reject = () => no(new Error('could not draw')); })
                : Promise.resolve();
              const a: Asked = {
                n, canvas, width: viewport.width, pixels: canvas.width * canvas.height, installedBefore, settled: !control.hold,
                resolve: () => { a.settled = true; resolve(); },
                reject: () => { a.settled = true; reject(); },
              };
              asked.push(a);
              mostOutstanding = Math.max(mostOutstanding, outstanding());
              return { promise, cancel() { cancels.push(n); } };
            },
          }),
        }),
      };
    },
  };
  return { pdfjs, calls, renders, cancels, asked, control, outstanding, most: () => mostOutstanding };
}

function start(pdfjs: PdfJs) {
  const container = document.createElement('div');
  document.body.appendChild(container);
  const reports: ViewerMessage[] = [];
  const waiters: [string, (m: ViewerMessage) => void][] = [];
  const next = (t: string) => new Promise<ViewerMessage>((resolve) => {
    const seen = reports.find((m) => m.t === t);
    if (seen) resolve(seen); else waiters.push([t, resolve]);
  });
  startViewer({
    win: window, container, loadPdfjs: async () => pdfjs,
    post: (m) => {
      reports.push(m);
      for (const [t, resolve] of waiters) if (t === m.t) resolve(m);
    },
  });
  return { container, reports, next };
}

function fromParent(data: unknown) {
  window.dispatchEvent(new MessageEvent('message', { data, source: window }));
}

/** Starts the viewer on `pdfjs` and hands it a document. */
async function opened(pdfjs: PdfJs) {
  const v = start(pdfjs);
  await v.next('ready');
  fromParent({ t: 'pdf', bytes: new ArrayBuffer(4) });
  return v;
}

/** One of the test window's animation frames, then one more: the viewer's
 *  own frame, asked for during the first, has run. */
async function twoFrames(): Promise<void> {
  for (let i = 0; i < 2; i++) await new Promise<void>((r) => requestAnimationFrame(() => r()));
}

/** A two-finger pinch on `on` that spreads the fingers from `from` to `to`
 *  px apart and lifts them: the zoom it commits is the current one times
 *  `to / from`. */
function pinchTo(on: HTMLElement, from: number, to: number) {
  const finger = fingersOn(on);
  finger('pointerdown', 1, 100, 100);
  finger('pointerdown', 2, 100 + from, 100);
  finger('pointermove', 2, 100 + to, 100);
  finger('pointerup', 2, 100 + to, 100);
  finger('pointerup', 1, 100, 100);
}

test('a message whose source is not the parent window is ignored', async () => {
  const { pdfjs, calls } = fakePdfjs(1);
  const { next, reports } = start(pdfjs);
  await next('ready');

  const stranger = document.createElement('iframe');
  document.body.appendChild(stranger);
  const foreign = new Uint8Array([1, 2, 3]).buffer;
  window.dispatchEvent(new MessageEvent('message', { data: { t: 'pdf', bytes: foreign }, source: stranger.contentWindow }));

  const mine = new Uint8Array([9, 9]).buffer;
  fromParent({ t: 'pdf', bytes: mine });
  await next('rendered');
  expect(calls).toHaveLength(1);
  expect(Array.from(calls[0]!.data as Uint8Array)).toEqual([9, 9]);
  expect(reports.map((m) => m.t).filter((t) => t !== 'did')).toEqual(['ready', 'rendered']);
});

test('the parent’s document is opened with the measured options and every page is counted', async () => {
  const { pdfjs, calls } = fakePdfjs(3);
  const { next, container } = start(pdfjs);
  await next('ready');
  expect(pdfjs.GlobalWorkerOptions.workerSrc).toBe(WORKER_SRC);
  expect(WORKER_SRC).toBe('/pdfjs/pdf.worker.min.mjs');
  fromParent({ t: 'pdf', bytes: new Uint8Array([37, 80, 68, 70]).buffer });
  const rendered = await next('rendered');
  expect(rendered).toEqual({ t: 'rendered', numPages: 3 });
  expect(calls[0]!.opts).toEqual({ useSystemFonts: true, disableAutoFetch: true, useWasm: false });
  expect(DOCUMENT_OPTIONS).toEqual(calls[0]!.opts);
  expect(container.querySelectorAll('[data-page]')).toHaveLength(3);
});

test('a document pdf.js cannot open is reported fatal', async () => {
  const { pdfjs } = fakePdfjs(1, true);
  const { next } = start(pdfjs);
  await next('ready');
  fromParent({ t: 'pdf', bytes: new ArrayBuffer(4) });
  expect(await next('fatal')).toEqual({ t: 'fatal' });
});

test('zoom is bounded from 1x to 4x and resizes every page placeholder', async () => {
  const { pdfjs } = fakePdfjs(2);
  const { next, container } = start(pdfjs);
  await next('ready');
  fromParent({ t: 'pdf', bytes: new ArrayBuffer(4) });
  await next('rendered');
  const page = container.querySelector('[data-page="1"]') as HTMLElement;
  const fitted = parseFloat(page.style.width);
  expect(fitted).toBeGreaterThan(0);

  pinchTo(container, 10, 100);
  expect(parseFloat(page.style.width)).toBeCloseTo(fitted * MAX_ZOOM, 3);
  pinchTo(container, 400, 25);
  expect(parseFloat(page.style.width)).toBeCloseTo(fitted * MIN_ZOOM, 3);
  pinchTo(container, 100, 200);
  expect(parseFloat(page.style.width)).toBeCloseTo(fitted * 2, 3);
  expect(parseFloat(page.style.height) / parseFloat(page.style.width)).toBeCloseTo(792 / 612, 3);
});

test('the viewer reports each drawing, each zoom and each resize, and a pinch from start to end', async () => {
  const { pdfjs } = fakePdfjs(2);
  const { next, container, reports } = start(pdfjs);
  await next('ready');
  fromParent({ t: 'pdf', bytes: new ArrayBuffer(4) });
  await next('rendered');
  const did = () => reports.filter((m) => m.t === 'did' || m.t === 'pinch');
  expect(did()).toEqual([1, 2].map((page) => ({ t: 'did', change: 'drawn', zoom: 1, page, ms: expect.any(Number), canvasMib: expect.any(Number) })));
  reports.length = 0;

  pinchTo(container, 100, 200);
  window.dispatchEvent(new Event('resize'));
  expect(did().filter((m) => m.t === 'did')).toEqual([
    { t: 'did', change: 'zoom', zoom: 2 },
    { t: 'did', change: 'resize', zoom: 2, width: window.innerWidth, height: window.innerHeight },
  ]);
  reports.length = 0;

  const finger = fingersOn(container);
  finger('pointerdown', 1, 100, 100);
  finger('pointerdown', 2, 200, 100);
  finger('pointermove', 2, 300, 100);
  finger('pointerup', 2, 300, 100);
  expect(did().filter((m) => m.t === 'pinch')).toEqual([
    { t: 'pinch', phase: 'start', moves: 0, ratio: 1 },
    { t: 'pinch', phase: 'end', moves: 1, ratio: 2 },
  ]);
});

// Mutation: `pointercancel` calls `end`.
test('a cancelled pinch changes no zoom', async () => {
  const { pdfjs } = fakePdfjs(2);
  const { next, container, reports } = start(pdfjs);
  await next('ready');
  fromParent({ t: 'pdf', bytes: new ArrayBuffer(4) });
  await next('rendered');
  const finger = fingersOn(container);
  finger('pointerdown', 1, 100, 100);
  finger('pointerdown', 2, 200, 100);
  finger('pointermove', 2, 275, 100);
  expect(container.style.transform).toBe('scale(1.75)');
  finger('pointercancel', 2, 275, 100);
  finger('pointercancel', 1, 100, 100);
  expect(reports.filter((m) => m.t === 'did' && m.change === 'zoom')).toEqual([]);
  expect(container.style.transform).toBe('');
  expect(container.style.transformOrigin).toBe('');
});

test('a page is drawn at full density until it would need more than its share of screens', () => {
  const a4 = { width: 595, height: 842 };
  // The operator's phone: a 393x852 screen at 3 device px each.
  const screen = 393 * 852 * 9;
  expect(pageCap(screen), 'written out: raising the cap fails here').toBe(4520286);
  const fit = 377 / 595;
  // Unzoomed in portrait: the screen's full density.
  expect(drawScale(a4, fit, 3, screen)).toBeCloseTo(fit * 3);
  // At 253%: no more than PAGE_SCREENS screens of pixels, so less than full density.
  const zoomed = drawScale(a4, fit * 2.53, 3, screen);
  expect(a4.width * a4.height * zoomed ** 2).toBeCloseTo(PAGE_SCREENS * screen, -3);
  expect(zoomed).toBeLessThan(fit * 2.53 * 3);
  // A huge screen still meets the per-canvas ceiling.
  const huge = drawScale(a4, 10, 3, 1e9);
  expect(a4.width * a4.height * huge ** 2).toBeCloseTo(MAX_CANVAS_PIXELS, -3);
});

// Mutation: the release boundary at three and four screens comes back.
test('canvases outside the drawn span are released, and the pages in it are drawn nearest first', () => {
  const screen = 800;
  const pageHeight = 1000;
  // Scrolled so the middle of page 20 (index 19) is at the top of the screen.
  const scrolled = 19 * pageHeight + 500;
  const rects = Array.from({ length: 40 }, (_, i) => ({
    top: i * pageHeight - scrolled, bottom: (i + 1) * pageHeight - scrolled,
  }));
  const plan = planPages(rects, screen, rects.map(() => 1), 1e9);
  // From one screen above (-800) to two below (1600): the two pages on
  // screen, then page 19 (500 px above), then page 22 (700 px below).
  expect(plan.render).toEqual([19, 20, 18, 21]);
  expect(plan.release).toEqual(rects.map((_, i) => i).filter((i) => ![18, 19, 20, 21].includes(i)));
});

// Mutation: the budget check is dropped.
test('six short pages in the span: the two farthest are not drawn', () => {
  const cap = 4520286;
  const rects = [-600, -292, 16, 324, 632, 940].map((top) => ({ top, bottom: top + 300 }));
  const plan = planPages(rects, 674, rects.map(() => cap), 4 * cap);
  // The four meeting the screen, in page order; page 6 (266 px below) is
  // nearer than page 1 (300 px above), and does not fit, so neither is drawn.
  expect(plan.render).toEqual([1, 2, 3, 4]);
  expect(plan.release).toEqual([0, 5]);
});

// Mutation: the cap is taken from `innerWidth * innerHeight`.
test('the page cap follows the device screen, not the frame', async () => {
  // The operator's phone turned to landscape: the frame is wider than the
  // screen is, and iOS keeps `screen` as it was.
  fakeLayout({ innerWidth: 852, innerHeight: 674, screen: [393, 852], dpr: 3 });
  const { pdfjs, asked } = fakePdfjs(3);
  const { next } = await opened(pdfjs);
  await next('rendered');
  expect(asked.length).toBeGreaterThan(0);
  for (const a of asked) expect(a.pixels, `page ${a.n}`).toBeLessThanOrEqual(4520286);
});

// Mutation: a drawing is keyed by the zoom, not by its width.
test('a drawing finished after a resize is not taken as current', async () => {
  // Neither width reaches the cap: 1.5 million pixels.
  const layout = fakeLayout({ innerWidth: 400, innerHeight: 600, screen: [1000, 1000], dpr: 1 });
  const { pdfjs, asked } = fakePdfjs(1, false, true);
  const { next } = await opened(pdfjs);
  await vi.waitFor(() => expect(asked).toHaveLength(1));
  layout.resize(600);
  // Ended before the viewer's frame after the resize runs.
  asked[0]!.resolve();
  await next('rendered');
  await vi.waitFor(() => expect(asked).toHaveLength(2));
  expect(asked[1]!.n).toBe(1);
  expect(asked[1]!.width).not.toBeCloseTo(asked[0]!.width, 3);
});

// Mutation: a failed drawing leaves its task set.
test('a failed drawing is tried again once at that width', async () => {
  const layout = fakeLayout({ innerWidth: 400, innerHeight: 600, screen: [1000, 1000], dpr: 1 });
  const { pdfjs, asked } = fakePdfjs(1, false, true);
  const { next } = await opened(pdfjs);
  await vi.waitFor(() => expect(asked).toHaveLength(1));
  asked[0]!.reject();
  await next('rendered');
  layout.scroll(1);
  await vi.waitFor(() => expect(asked, 'tried again on the next update').toHaveLength(2));
  asked[1]!.reject();
  for (const to of [2, 3]) {
    layout.scroll(to);
    await twoFrames();
  }
  expect(asked, 'not tried a third time at that width').toHaveLength(2);
});

// Mutation: every planned page is drawn at once.
test('one drawing at a time', async () => {
  // Three pages 497 px tall in a span from -600 to 1200.
  fakeLayout({ innerWidth: 400, innerHeight: 600, screen: [1000, 1000], dpr: 1 });
  const { pdfjs, asked, most } = fakePdfjs(3, false, true);
  const { next } = await opened(pdfjs);
  await vi.waitFor(() => expect(asked).toHaveLength(1));
  await twoFrames();
  expect(asked, 'the second page waits for the first').toHaveLength(1);
  for (let i = 0; i < 3; i++) {
    await vi.waitFor(() => expect(asked).toHaveLength(i + 1));
    asked[i]!.resolve();
  }
  await next('rendered');
  expect(asked.map((a) => a.n)).toEqual([1, 2, 3]);
  expect(most(), 'drawings in flight at once').toBe(1);
});

// Mutation: a release lets the next drawing start before the cancelled one settles.
test('one drawing at a time across a release', async () => {
  const layout = fakeLayout({ innerWidth: 400, innerHeight: 600, screen: [1000, 1000], dpr: 1 });
  const { pdfjs, asked, cancels } = fakePdfjs(3, false, true);
  await opened(pdfjs);
  await vi.waitFor(() => expect(asked).toHaveLength(1));
  // Page 1 ends 695 px above the screen: out of the span, so released.
  layout.scroll(1200);
  await twoFrames();
  expect(cancels).toEqual([1]);
  expect(asked, 'nothing starts while the cancelled drawing holds its canvas').toHaveLength(1);
  asked[0]!.resolve();
  await vi.waitFor(() => expect(asked).toHaveLength(2));
  expect(asked[0]!.canvas.width, 'the superseded drawing gave its canvas back').toBe(0);
  // Page 3 meets the screen, page 2 ends 190 px above it.
  expect(asked[1]!.n).toBe(3);
});

// Mutation: a replaced update's waiters are dropped.
test('an update replaced while drawing still resolves', async () => {
  const layout = fakeLayout({ innerWidth: 400, innerHeight: 600, screen: [1000, 1000], dpr: 1 });
  const { pdfjs, asked } = fakePdfjs(1, false, true);
  const { next } = await opened(pdfjs);
  await vi.waitFor(() => expect(asked).toHaveLength(1));
  layout.scroll(1);
  await twoFrames();
  asked[0]!.resolve();
  expect(await next('rendered')).toEqual({ t: 'rendered', numPages: 1 });
});

/** Forty short, wide pages, 100x10 at 100%, on a 100x100 screen at 1x: a
 *  page's cap is 15,000 pixels, so at 400% (400x40) each is capped and four
 *  fill the budget, and at 100% the span holds far more pages than four. */
const SHORT = { innerWidth: 116, innerHeight: 200, screen: [100, 100] as [number, number], dpr: 1 };
const SHORT_CAP = 15000;
async function zoomedShortPages() {
  fakeLayout(SHORT);
  const pdf = fakePdfjs(40, false, false, { width: 100, height: 10 });
  const v = await opened(pdf.pdfjs);
  await v.next('rendered');
  const drawn = () => Array.from(v.container.querySelectorAll<HTMLElement>('.page')).map((el) => {
    const c = el.querySelector('canvas');
    return { el, width: c ? c.width : 0, pixels: c ? c.width * c.height : 0 };
  });
  pinchTo(v.container, 100, 400);
  await vi.waitFor(() => expect(drawn().filter((p) => p.width > 100)).toHaveLength(4));
  return { ...pdf, ...v, drawn };
}

// Mutation: a page counts at its planned size only.
test('an installed drawing larger than the planned one counts at its own size', async () => {
  const { container, asked, control, drawn } = await zoomedShortPages();
  expect(drawn().reduce((n, p) => n + p.pixels, 0)).toBeGreaterThan(3 * SHORT_CAP);
  const from = asked.length;
  control.hold = true;
  pinchTo(container, 400, 100);
  // Each redraw ends only after the check on the one before, so every
  // drawing starts from the canvases the plan left. A drawing starts as the
  // one before settles, so once the frames after it have run, a drawing not
  // yet asked for will not be.
  expect(asked.length, 'the zoom out asked for a drawing').toBeGreaterThan(from);
  for (let i = from; i < asked.length; i++) {
    const a = asked[i]!;
    expect(a.installedBefore, `drawing ${i - from + 1} after the zoom out started beside ${a.installedBefore} px`).toBeLessThanOrEqual(4 * SHORT_CAP);
    expect(a.installedBefore + a.pixels).toBeLessThanOrEqual(5 * SHORT_CAP);
    a.resolve();
    await twoFrames();
  }
  expect(asked.length - from, 'every page meeting the screen was drawn again').toBeGreaterThan(4);
});

// Mutation: the viewer does not plan again when the queue drains.
test('after a zoom out, a page on screen left out by the budget is drawn once the others are redrawn', async () => {
  const { container, drawn } = await zoomedShortPages();
  pinchTo(container, 400, 100);
  await vi.waitFor(() => {
    const shown = drawn().filter((p) => {
      const r = p.el.getBoundingClientRect();
      return r.bottom > 0 && r.top < SHORT.innerHeight;
    });
    expect(shown.length).toBeGreaterThan(4);
    expect(shown.map((p) => p.width)).toEqual(shown.map(() => 100));
  });
});

test('scrolling while a page is still drawing leaves that drawing alone', async () => {
  const { pdfjs, renders, cancels } = fakePdfjs(1, false, true);
  const { next, container } = start(pdfjs);
  await next('ready');
  fromParent({ t: 'pdf', bytes: new ArrayBuffer(4) });
  // The first drawing never finishes, so wait for it to start instead.
  while (renders.length === 0) await new Promise<void>((r) => requestAnimationFrame(() => r()));
  expect(container.querySelectorAll('[data-page]')).toHaveLength(1);
  for (let i = 0; i < 2; i++) {
    window.dispatchEvent(new Event('scroll'));
    await new Promise<void>((r) => requestAnimationFrame(() => r()));
    // One more frame: the viewer's own scroll frame runs after this one was queued.
    await new Promise<void>((r) => requestAnimationFrame(() => r()));
  }
  expect(renders).toEqual([1]);
  expect(cancels).toEqual([]);
});

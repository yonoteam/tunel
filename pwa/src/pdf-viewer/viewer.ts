// The in-app PDF viewer. It runs in a `sandbox="allow-scripts"` frame (an
// opaque origin) under a CSP that allows only scripts from this server, so a
// PDF is drawn by pdf.js without ever being laid out on the app origin. The app
// sends the bytes by `postMessage` and the viewer answers with what happened.
//
//   viewer -> parent  {t:'ready'}  {t:'rendered', numPages}  {t:'fatal'}
//                     {t:'pinch', phase, moves, ratio}  {t:'did', ...}
//                     (what the viewer did, for the diagnostics recorder)
//   parent -> viewer  {t:'pdf', bytes}  (an ArrayBuffer, transferred)
//
// pdf.js cannot start its worker in an opaque origin, so it falls back to the
// main thread. That is expected and was measured to work.

import { PINCH_EVENT, trackPinch, type PinchDetail } from '../views/pinch.js';
import { holdPlace } from '../hold-place.js';

/** What the viewer did: its zoom set, its frame resized, or a page drawn,
 *  how long the drawing took in milliseconds, and the memory all page
 *  drawings hold after it, in MiB. */
export type ViewerDid =
  | { change: 'zoom'; zoom: number }
  | { change: 'resize'; zoom: number; width: number; height: number }
  | { change: 'drawn'; zoom: number; page: number; ms: number; canvasMib: number };

export type ViewerMessage =
  | { t: 'ready' }
  | { t: 'rendered'; numPages: number }
  | { t: 'fatal' }
  | ({ t: 'pinch' } & PinchDetail)
  | ({ t: 'did' } & ViewerDid);

interface Viewport { width: number; height: number }
interface RenderTask { promise: Promise<void>; cancel(): void }
export interface PdfPage {
  getViewport(p: { scale: number }): Viewport;
  render(p: { canvas: HTMLCanvasElement; viewport: Viewport }): RenderTask;
}
export interface PdfDocument { numPages: number; getPage(n: number): Promise<PdfPage> }
/// The part of pdf.js the viewer uses.
export interface PdfJs {
  GlobalWorkerOptions: { workerSrc: string };
  getDocument(src: { data: Uint8Array } & typeof DOCUMENT_OPTIONS): { promise: Promise<PdfDocument> };
}

export const PDFJS_SRC = '/pdfjs/pdf.min.mjs';
export const WORKER_SRC = '/pdfjs/pdf.worker.min.mjs';
/// Fonts from the system where the PDF does not embed them, nothing fetched
/// (the frame may not fetch), and no WebAssembly (the CSP forbids it, so
/// pdf.js would try and fail for every function that could use it).
export const DOCUMENT_OPTIONS = {
  useSystemFonts: true, disableAutoFetch: true, useWasm: false,
} as const;
export const MIN_ZOOM = 1;
export const MAX_ZOOM = 4;
/// The largest canvas one page is drawn into. iOS Safari refuses canvases
/// above 4096x4096 pixels and draws nothing, so at high zoom a page is drawn
/// at a lower pixel density instead of not at all. On a phone the screen cap
/// below is lower; this is the ceiling for large screens.
export const MAX_CANVAS_PIXELS = 4096 * 4096;
/// A page is drawn with at most this many screens' worth of device pixels,
/// the device's screen (`screen`), not the frame: a frame resized mid-turn
/// cannot enlarge it, and iOS keeps `screen` fixed across a rotation. On a
/// 393x852 iPhone at 3x that is 4,520,286 pixels. Zoomed to 253%, three pages
/// drawn at the screen's full density held 138 MiB and the phone closed the
/// app. Capped, a zoomed page is drawn a little less sharply, and an unzoomed
/// page in portrait is not affected.
export const PAGE_SCREENS = 1.5;
/// How many page caps' worth of pixels the drawn pages may hold together.
/// With one more drawing in flight, the page canvases never hold more than
/// five caps: 90,405,720 bytes on that iPhone, which held 102 MiB without
/// closing.
export const BUDGET_CAPS = 4;

/// The most pixels one page's drawing may have, on a screen of
/// `screenPixels` device pixels.
export function pageCap(screenPixels: number): number {
  return Math.min(MAX_CANVAS_PIXELS, PAGE_SCREENS * screenPixels);
}

/// The scale a page is drawn at: `cssScale` CSS pixels per PDF unit at the
/// screen's density, unless that needs more pixels than the page may have.
export function drawScale(page: Viewport, cssScale: number, dpr: number, screenPixels: number): number {
  const scale = cssScale * dpr;
  const cap = pageCap(screenPixels);
  const pixels = page.width * page.height * scale * scale;
  return pixels > cap ? scale * Math.sqrt(cap / pixels) : scale;
}
const PAGE_MARGIN = 8;

type Rect = { top: number; bottom: number };
/// A page is in the drawn span when any of it is within one screen above the
/// visible area or two below.
const inSpan = (r: Rect, screen: number) => r.bottom > -screen && r.top < 2 * screen;
/// How far a page is from the visible area, 0 when it meets it.
const distance = (r: Rect, screen: number) =>
  r.bottom > 0 && r.top < screen ? 0 : r.bottom <= 0 ? -r.bottom : r.top - screen;

/// Which pages to draw and which drawings to let go, from each page's place
/// relative to the screen (`top`/`bottom` in CSS pixels, 0 is the top of the
/// screen) and its pixels (`pixels[i]`: the larger of page i's installed
/// drawing and the one it would be drawn at now). The pages in the drawn span
/// are taken nearest the screen first, ties in page order, while their pixels
/// add up to at most `budget`. The first page that does not fit ends the walk,
/// so a farther page never takes the place of a nearer one. `render` is the
/// pages taken, nearest first; `release` is every other page. The budget, not
/// the span, bounds the memory: short wide pages fit more than four capped
/// drawings in the span.
export function planPages(rects: Rect[], screen: number, pixels: number[], budget: number): { render: number[]; release: number[] } {
  const near = rects
    .map((r, i) => ({ i, d: distance(r, screen), within: inSpan(r, screen) }))
    .filter((p) => p.within)
    .sort((a, b) => a.d - b.d || a.i - b.i);
  const render: number[] = [];
  let sum = 0;
  for (const { i } of near) {
    sum += pixels[i] ?? 0;
    if (sum > budget) break;
    render.push(i);
  }
  const kept = new Set(render);
  return { render, release: rects.map((_, i) => i).filter((i) => !kept.has(i)) };
}

const clampZoom = (z: number) => Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, Number.isFinite(z) ? z : MIN_ZOOM));

interface PageSlot {
  page: PdfPage;
  base: Viewport;          // at scale 1
  el: HTMLElement;         // the placeholder, sized before anything is drawn
  canvas: HTMLCanvasElement | null;
  drawnAt: number;         // the CSS width the canvas was drawn for, 0 when none
  task: RenderTask | null;
  taskAt: number;          // the CSS width that drawing is for
  failedAt: number;        // the CSS width a drawing failed at, 0 when none
  failures: number;        // how many drawings failed at `failedAt`
}

/// The drawing in flight: there is at most one. It stays here until its
/// promise settles, even once its page is released, because pdf.js holds its
/// canvas until then.
interface Drawing { s: PageSlot; task: RenderTask; cancelled: boolean }

/// A page whose drawing failed this many times at one width is not tried
/// again at that width.
const TRIES = 2;

const zero = (c: HTMLCanvasElement) => {
  // A zero-sized canvas gives its memory back at once on iOS.
  c.width = 0;
  c.height = 0;
};

export function startViewer(deps: {
  win: Window;
  container: HTMLElement;
  loadPdfjs(): Promise<PdfJs>;
  post?(m: ViewerMessage): void;
}): void {
  const { win, container } = deps;
  const post = deps.post ?? ((m: ViewerMessage) => win.parent.postMessage(m, '*'));
  let pdfjs: PdfJs | null = null;
  let opened = false;
  let slots: PageSlot[] = [];
  let zoom = MIN_ZOOM;
  let frame = 0;
  // The pages still to draw, nearest the screen first; a new plan replaces it.
  let queue: PageSlot[] = [];
  let active: Drawing | null = null;
  // The plan left out a page in the span: plan again once the queue drains.
  let replan = false;
  // Callers of `update` waiting for the queue to drain.
  let idle: (() => void)[] = [];

  const fittedWidth = () => Math.max(1, win.innerWidth - 2 * PAGE_MARGIN);
  const fitScale = (s: PageSlot) => fittedWidth() / s.base.width;
  /// The CSS width a page is laid out at now. A drawing is current when it
  /// was made for this width, so a zoom and a rotation are the same case.
  const widthOf = (s: PageSlot) => fitScale(s) * zoom * s.base.width;
  const dprOf = () => win.devicePixelRatio || 1;
  const screenPixels = () => Math.max(1, win.screen.width * win.screen.height) * dprOf() ** 2;
  const viewportOf = (s: PageSlot) =>
    s.page.getViewport({ scale: drawScale(s.base, fitScale(s) * zoom, dprOf(), screenPixels()) });
  const pixelsOf = (v: Viewport) => Math.floor(v.width) * Math.floor(v.height);
  const installed = (s: PageSlot) => (s.canvas ? s.canvas.width * s.canvas.height : 0);
  const needsDrawing = (s: PageSlot) => {
    const w = widthOf(s);
    if (s.canvas && s.drawnAt === w) return false;
    if (s.task && s.taskAt === w) return false;
    return !(s.failedAt === w && s.failures >= TRIES);
  };

  function layout() {
    for (const s of slots) {
      const k = fitScale(s) * zoom;
      s.el.style.width = `${s.base.width * k}px`;
      s.el.style.height = `${s.base.height * k}px`;
    }
  }

  function clearTask(s: PageSlot) {
    s.task = null;
    s.taskAt = 0;
  }

  function cancel(d: Drawing) {
    d.cancelled = true;
    d.task.cancel();
  }

  function release(s: PageSlot) {
    if (active && active.task === s.task) cancel(active);
    else s.task?.cancel();
    clearTask(s);
    if (s.canvas) {
      zero(s.canvas);
      s.canvas.remove();
      s.canvas = null;
    }
    s.drawnAt = 0;
  }

  // Draws into a fresh canvas and swaps it in when done, so the old drawing
  // (stretched by CSS) stays on screen while a zoom re-renders.
  function start(s: PageSlot) {
    const width = widthOf(s);
    const at = zoom;
    const began = win.performance.now();
    const viewport = viewportOf(s);
    const canvas = win.document.createElement('canvas');
    canvas.width = Math.floor(viewport.width);
    canvas.height = Math.floor(viewport.height);
    canvas.style.cssText = 'display:block;width:100%;height:100%';
    const task = s.page.render({ canvas, viewport });
    s.task = task;
    s.taskAt = width;
    const d: Drawing = { s, task, cancelled: false };
    active = d;
    task.promise.then(() => {
      // Superseded: released, or the page's width changed while it drew.
      if (s.task !== task || widthOf(s) !== width) {
        zero(canvas);
        if (s.task === task) clearTask(s);
        return;
      }
      clearTask(s);
      if (s.canvas) {
        zero(s.canvas);
        s.canvas.replaceWith(canvas);
      } else {
        s.el.appendChild(canvas);
      }
      s.canvas = canvas;
      s.drawnAt = width;
      const bytes = slots.reduce((n, o) => n + installed(o) * 4, 0);
      post({
        t: 'did', change: 'drawn', zoom: at, page: slots.indexOf(s) + 1,
        ms: Math.round(win.performance.now() - began), canvasMib: Math.round(bytes / 1048576),
      });
    }, () => {
      // Cancelled by a newer plan or a release, or the page could not be
      // drawn. The placeholder stays, and the rest of the paper still shows.
      // A page that failed is tried once more at that width, not on every
      // scroll frame.
      zero(canvas);
      if (s.task === task) clearTask(s);
      if (d.cancelled) return;
      if (s.failedAt === width) s.failures += 1;
      else { s.failedAt = width; s.failures = 1; }
    }).finally(() => {
      active = null;
      pump();
    });
  }

  // Starts the next drawing the queue holds, one at a time. When the queue
  // drains, plans again if the last plan left a page out, and otherwise
  // settles every waiting `update`.
  function pump() {
    if (active) return;
    for (let s = queue.shift(); s; s = queue.shift()) {
      if (!needsDrawing(s)) continue;
      start(s);
      return;
    }
    if (replan) { replan = false; plan(); return; }
    const done = idle;
    idle = [];
    for (const settle of done) settle();
  }

  function plan() {
    const screen = win.innerHeight || 1;
    const rects = slots.map((s) => s.el.getBoundingClientRect());
    // Each page counts at the larger of the drawing it holds and the one it
    // would be drawn at, so a drawing is replaced without the two together
    // exceeding the budget.
    const pixels = slots.map((s) => Math.max(installed(s), pixelsOf(viewportOf(s))));
    const p = planPages(rects, screen, pixels, BUDGET_CAPS * pageCap(screenPixels()));
    for (const i of p.release) release(slots[i]!);
    queue = p.render.map((i) => slots[i]!);
    // A drawing for a width that is no longer the page's is not worth finishing.
    if (active && active.s.task === active.task && active.s.taskAt !== widthOf(active.s)) cancel(active);
    const leftOut = rects.some((r, i) => inSpan(r, screen) && !p.render.includes(i));
    // Planning again waits for a drawing to change what the pages hold. A
    // plan with nothing to draw starts no queue, so planning again ends.
    replan = leftOut && (active !== null || queue.some(needsDrawing));
    pump();
  }

  /// Plans the pages near the screen and draws them. Settles when every
  /// drawing asked for, by this call or a later one, is done.
  function update(): Promise<void> {
    const settled = new Promise<void>((resolve) => { idle.push(resolve); });
    plan();
    return settled;
  }

  function scheduleUpdate() {
    if (frame) return;
    frame = win.requestAnimationFrame(() => { frame = 0; void update(); });
  }

  // Notes the place of the document at the screen point (x, y), as a
  // fraction of the page at that height, and returns the call that scrolls
  // that place back to the point once the pages are laid out again. A place
  // on its page, not a scroll offset: the margins between pages do not grow
  // with the pages, so a scaled offset moved the text 86 px on page 7 at
  // 253%, and an unchanged one moved a rotated view from page 7 to page 3.
  function hold(x: number, y: number): () => void {
    const page = slots.find((s) => s.el.getBoundingClientRect().bottom >= y) ?? slots[slots.length - 1];
    if (!page) return () => {};
    const back = holdPlace(page.el, x, y);
    return () => {
      const d = back();
      if (d) win.scrollTo(win.scrollX + d.dx, win.scrollY + d.dy);
    };
  }

  // A zoom keeps the place under the fingers' midpoint `at`.
  function setZoom(next: number, at: { x: number; y: number }) {
    const z = clampZoom(next);
    if (z === zoom) return;
    const back = hold(at.x, at.y);
    zoom = z;
    post({ t: 'did', change: 'zoom', zoom });
    layout();
    back();
    void update();
  }

  async function open(bytes: ArrayBuffer) {
    const doc = await pdfjs!.getDocument({ data: new Uint8Array(bytes), ...DOCUMENT_OPTIONS }).promise;
    const fresh: PageSlot[] = [];
    for (let n = 1; n <= doc.numPages; n++) {
      const page = await doc.getPage(n);
      const el = win.document.createElement('div');
      el.dataset.page = String(n);
      el.className = 'page';
      fresh.push({ page, base: page.getViewport({ scale: 1 }), el, canvas: null, drawnAt: 0, task: null, taskAt: 0, failedAt: 0, failures: 0 });
    }
    slots = fresh;
    container.replaceChildren(...slots.map((s) => s.el));
    layout();
    await update();
    post({ t: 'rendered', numPages: doc.numPages });
  }

  win.addEventListener('message', (e: MessageEvent) => {
    // Only the app that framed this viewer may drive it.
    if (e.source !== win.parent) return;
    const data = e.data as { t?: unknown; bytes?: unknown } | null;
    if (data?.t === 'pdf') {
      if (opened || !pdfjs) return;
      opened = true;
      if (!(data.bytes instanceof ArrayBuffer)) { post({ t: 'fatal' }); return; }
      open(data.bytes).catch(() => post({ t: 'fatal' }));
    }
  });

  // A two-finger pinch scales the pages with a CSS transform while the
  // fingers move, then redraws the visible pages at the new zoom. One finger
  // scrolls natively (`touch-action: pan-x pan-y` on the container).
  let mid = { x: 0, y: 0 };
  let pinchRatio = 1;
  trackPinch(container, {
    begin(at) {
      mid = at;
      pinchRatio = 1;
      const r = container.getBoundingClientRect();
      container.style.transformOrigin = `${at.x - r.left}px ${at.y - r.top}px`;
    },
    move(ratio) {
      pinchRatio = clampZoom(zoom * ratio) / zoom;
      container.style.transform = `scale(${pinchRatio})`;
    },
    end() {
      container.style.transform = '';
      container.style.transformOrigin = '';
      setZoom(zoom * pinchRatio, mid);
    },
    // A cancelled pinch commits no zoom: the scroll and the drawings stay.
    cancel() {
      container.style.transform = '';
      container.style.transformOrigin = '';
    },
  });

  container.addEventListener(PINCH_EVENT, (e) => {
    const { phase, moves, ratio } = (e as CustomEvent<PinchDetail>).detail;
    post({ t: 'pinch', phase, moves, ratio });
  });

  win.addEventListener('scroll', scheduleUpdate, { passive: true });
  // A rotation changes the fitted width, so every drawing is stale by its
  // width, and the place at the screen's top-left stays there: the page
  // being read stays.
  win.addEventListener('resize', () => {
    post({ t: 'did', change: 'resize', zoom, width: win.innerWidth, height: win.innerHeight });
    const back = hold(0, 0);
    layout();
    back();
    scheduleUpdate();
  });

  deps.loadPdfjs().then((lib) => {
    lib.GlobalWorkerOptions.workerSrc = WORKER_SRC;
    pdfjs = lib;
    post({ t: 'ready' });
  }, () => post({ t: 'fatal' }));
}

// In the viewer page, start at once. Under test there is no `#pages`, and the
// test starts the viewer with its own pieces.
const pages = typeof document === 'undefined' ? null : document.getElementById('pages');
if (pages) {
  startViewer({
    win: window,
    container: pages,
    // A runtime URL, served beside this script, never bundled.
    loadPdfjs: () => import(/* @vite-ignore */ PDFJS_SRC) as Promise<PdfJs>,
  });
}

// The in-app PDF viewer. It runs in a `sandbox="allow-scripts"` frame (an
// opaque origin) under a CSP that allows only scripts from this server, so a
// PDF is drawn by pdf.js without ever being laid out on the app origin. The app
// sends the bytes by `postMessage` and the viewer answers with what happened.
//
//   viewer -> parent  {t:'ready'}  {t:'rendered', numPages}  {t:'fatal'}
//   parent -> viewer  {t:'pdf', bytes}  (an ArrayBuffer, transferred)
//                     {t:'zoom', scale}
//
// pdf.js cannot start its worker in an opaque origin, so it falls back to the
// main thread. That is expected and was measured to work.

export type ViewerMessage =
  | { t: 'ready' }
  | { t: 'rendered'; numPages: number }
  | { t: 'fatal' };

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
/// `isEvalSupported` is kept from the measured setup, but this pdf.js no
/// longer reads it. What stops `eval` is the CSP, which has no `unsafe-eval`.
export const DOCUMENT_OPTIONS = {
  isEvalSupported: false, useSystemFonts: true, disableAutoFetch: true, useWasm: false,
} as const;
export const MIN_ZOOM = 1;
export const MAX_ZOOM = 4;
/// The largest canvas one page is drawn into. iOS Safari refuses canvases
/// above 4096x4096 pixels and draws nothing, so at high zoom a page is drawn
/// at a lower pixel density instead of not at all.
export const MAX_CANVAS_PIXELS = 4096 * 4096;
const PAGE_MARGIN = 8;

/// Which pages to draw and which canvases to let go, from each page's place
/// relative to the screen (`top`/`bottom` in CSS pixels, 0 is the top of the
/// screen). Pages within one screen of the visible area are drawn. Canvases
/// more than three screens away are released, so a long paper never holds
/// every page's canvas.
export function planPages(rects: { top: number; bottom: number }[], screen: number): { render: number[]; release: number[] } {
  const render: number[] = [];
  const release: number[] = [];
  rects.forEach((r, i) => {
    if (r.bottom > -screen && r.top < 2 * screen) render.push(i);
    else if (r.bottom < -3 * screen || r.top > 4 * screen) release.push(i);
  });
  return { render, release };
}

const clampZoom = (z: number) => Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, Number.isFinite(z) ? z : MIN_ZOOM));

interface PageSlot {
  page: PdfPage;
  base: Viewport;          // at scale 1
  el: HTMLElement;         // the placeholder, sized before anything is drawn
  canvas: HTMLCanvasElement | null;
  drawnAt: number;         // the zoom the canvas was drawn at, 0 when none
  task: RenderTask | null; // the drawing in flight, if any
  taskAt: number;          // the zoom that drawing was started at
  pending: Promise<void> | null;
}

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

  const fittedWidth = () => Math.max(1, win.innerWidth - 2 * PAGE_MARGIN);
  const fitScale = (s: PageSlot) => fittedWidth() / s.base.width;

  function layout() {
    for (const s of slots) {
      const k = fitScale(s) * zoom;
      s.el.style.width = `${s.base.width * k}px`;
      s.el.style.height = `${s.base.height * k}px`;
    }
  }

  function release(s: PageSlot) {
    s.task?.cancel();
    s.task = null;
    s.taskAt = 0;
    s.pending = null;
    if (s.canvas) {
      // A zero-sized canvas gives its memory back at once on iOS.
      s.canvas.width = 0;
      s.canvas.height = 0;
      s.canvas.remove();
      s.canvas = null;
    }
    s.drawnAt = 0;
  }

  // Draws into a fresh canvas and swaps it in when done, so the old drawing
  // (stretched by CSS) stays on screen while a zoom re-renders.
  // A drawing already in flight at this zoom is left to finish: every scroll
  // asks again, and restarting it each time would never let a page appear.
  function draw(s: PageSlot): Promise<void> {
    if (s.drawnAt === zoom && s.canvas) return Promise.resolve();
    if (s.task && s.taskAt === zoom && s.pending) return s.pending;
    s.task?.cancel();
    const pending = drawNow(s);
    s.pending = pending;
    return pending;
  }

  async function drawNow(s: PageSlot): Promise<void> {
    const at = zoom;
    const dpr = win.devicePixelRatio || 1;
    let scale = fitScale(s) * at * dpr;
    const pixels = s.base.width * s.base.height * scale * scale;
    if (pixels > MAX_CANVAS_PIXELS) scale *= Math.sqrt(MAX_CANVAS_PIXELS / pixels);
    const viewport = s.page.getViewport({ scale });
    const canvas = win.document.createElement('canvas');
    canvas.width = Math.floor(viewport.width);
    canvas.height = Math.floor(viewport.height);
    canvas.style.cssText = 'display:block;width:100%;height:100%';
    const task = s.page.render({ canvas, viewport });
    s.task = task;
    s.taskAt = at;
    try {
      await task.promise;
    } catch {
      // Cancelled by a newer zoom or a release, or the page could not be
      // drawn. The placeholder stays, and the rest of the paper still shows.
      canvas.width = 0;
      canvas.height = 0;
      return;
    }
    if (s.task !== task) return;
    s.task = null;
    s.taskAt = 0;
    s.pending = null;
    if (s.canvas) {
      s.canvas.width = 0;
      s.canvas.height = 0;
      s.canvas.replaceWith(canvas);
    } else {
      s.el.appendChild(canvas);
    }
    s.canvas = canvas;
    s.drawnAt = at;
  }

  function update(): Promise<unknown> {
    const rects = slots.map((s) => s.el.getBoundingClientRect());
    const plan = planPages(rects, win.innerHeight || 1);
    for (const i of plan.release) release(slots[i]!);
    return Promise.all(plan.render.map((i) => draw(slots[i]!)));
  }

  function scheduleUpdate() {
    if (frame) return;
    frame = win.requestAnimationFrame(() => { frame = 0; void update(); });
  }

  function setZoom(next: number, anchor?: { x: number; y: number }) {
    const z = clampZoom(next);
    if (z === zoom) return;
    const k = z / zoom;
    // Keep the point under the fingers where it was.
    const ax = anchor?.x ?? 0;
    const ay = anchor?.y ?? 0;
    const x = (win.scrollX + ax) * k - ax;
    const y = (win.scrollY + ay) * k - ay;
    zoom = z;
    layout();
    win.scrollTo(x, y);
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
      fresh.push({ page, base: page.getViewport({ scale: 1 }), el, canvas: null, drawnAt: 0, task: null, taskAt: 0, pending: null });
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
    const data = e.data as { t?: unknown; bytes?: unknown; scale?: unknown } | null;
    if (data?.t === 'pdf') {
      if (opened || !pdfjs) return;
      opened = true;
      if (!(data.bytes instanceof ArrayBuffer)) { post({ t: 'fatal' }); return; }
      open(data.bytes).catch(() => post({ t: 'fatal' }));
    } else if (data?.t === 'zoom' && typeof data.scale === 'number') {
      setZoom(data.scale);
    }
  });

  // A two-finger pinch scales the pages with a CSS transform while the
  // fingers move, then redraws the visible pages at the new zoom. One finger
  // scrolls natively (`touch-action: pan-x pan-y` on the container).
  const pointers = new Map<number, { x: number; y: number }>();
  let pinch: { d0: number; mid: { x: number; y: number } } | null = null;
  let pinchRatio = 1;
  const distance = () => {
    const [a, b] = [...pointers.values()];
    return a && b ? Math.hypot(a.x - b.x, a.y - b.y) : 0;
  };
  const midpoint = () => {
    const [a, b] = [...pointers.values()];
    return a && b ? { x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 } : { x: 0, y: 0 };
  };
  container.addEventListener('pointerdown', (e: PointerEvent) => {
    pointers.set(e.pointerId, { x: e.clientX, y: e.clientY });
    if (pointers.size === 2) {
      const d0 = distance();
      if (d0 > 0) {
        pinch = { d0, mid: midpoint() };
        pinchRatio = 1;
        const r = container.getBoundingClientRect();
        container.style.transformOrigin = `${pinch.mid.x - r.left}px ${pinch.mid.y - r.top}px`;
      }
    }
  });
  container.addEventListener('pointermove', (e: PointerEvent) => {
    if (!pointers.has(e.pointerId)) return;
    pointers.set(e.pointerId, { x: e.clientX, y: e.clientY });
    if (!pinch) return;
    pinchRatio = clampZoom((zoom * distance()) / pinch.d0) / zoom;
    container.style.transform = `scale(${pinchRatio})`;
  });
  const lift = (e: PointerEvent) => {
    pointers.delete(e.pointerId);
    if (!pinch || pointers.size >= 2) return;
    const { mid } = pinch;
    pinch = null;
    container.style.transform = '';
    container.style.transformOrigin = '';
    setZoom(zoom * pinchRatio, mid);
  };
  container.addEventListener('pointerup', lift);
  container.addEventListener('pointercancel', lift);

  win.addEventListener('scroll', scheduleUpdate, { passive: true });
  // A rotation changes the fitted width, so every drawing is stale.
  win.addEventListener('resize', () => {
    for (const s of slots) { s.drawnAt = 0; s.taskAt = 0; }
    layout();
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

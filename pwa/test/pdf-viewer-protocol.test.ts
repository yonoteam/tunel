// @vitest-environment jsdom
import { test, expect, afterEach } from 'vitest';
import {
  startViewer, planPages, DOCUMENT_OPTIONS, WORKER_SRC, MAX_ZOOM, MIN_ZOOM,
  type PdfJs, type ViewerMessage,
} from '../src/pdf-viewer/viewer.js';

// The viewer runs in an opaque-origin frame and reports to `window.parent`.
// Here the parent is the test: messages it sends carry `source: window`
// (jsdom's top window is its own parent), and reports are collected through
// the `post` hook instead of being posted back to this window.

afterEach(() => { document.body.replaceChildren(); });
// jsdom has no scrolling. A zoom keeps the pinch point in place with
// `scrollTo`, which jsdom only reports as not implemented.
window.scrollTo = (() => {}) as typeof window.scrollTo;

function fakePdfjs(numPages = 2, fail = false, hold = false) {
  const calls: { data: unknown; opts: Record<string, unknown> }[] = [];
  const renders: number[] = [];
  const cancels: number[] = [];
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
            getViewport: ({ scale }: { scale: number }) => ({ width: 612 * scale, height: 792 * scale }),
            render: () => {
              renders.push(n);
              // `hold` leaves every drawing in flight, as a slow page would be.
              return { promise: hold ? new Promise<void>(() => {}) : Promise.resolve(), cancel() { cancels.push(n); } };
            },
          }),
        }),
      };
    },
  };
  return { pdfjs, calls, renders, cancels };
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

test('a message whose source is not the parent window is ignored', async () => {
  const { pdfjs, calls } = fakePdfjs(1);
  const { next, reports } = start(pdfjs);
  await next('ready');

  const stranger = document.createElement('iframe');
  document.body.appendChild(stranger);
  const foreign = new Uint8Array([1, 2, 3]).buffer;
  window.dispatchEvent(new MessageEvent('message', { data: { t: 'pdf', bytes: foreign }, source: stranger.contentWindow }));
  window.dispatchEvent(new MessageEvent('message', { data: { t: 'zoom', scale: 2 }, source: stranger.contentWindow }));

  // The parent's own document, sent after, is the only one opened.
  const mine = new Uint8Array([9, 9]).buffer;
  fromParent({ t: 'pdf', bytes: mine });
  await next('rendered');
  expect(calls).toHaveLength(1);
  expect(Array.from(calls[0]!.data as Uint8Array)).toEqual([9, 9]);
  expect(reports.map((m) => m.t)).toEqual(['ready', 'rendered']);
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
  expect(calls[0]!.opts).toEqual({ isEvalSupported: false, useSystemFonts: true, disableAutoFetch: true, useWasm: false });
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

  fromParent({ t: 'zoom', scale: 10 });
  expect(parseFloat(page.style.width)).toBeCloseTo(fitted * MAX_ZOOM, 3);
  fromParent({ t: 'zoom', scale: 0.25 });
  expect(parseFloat(page.style.width)).toBeCloseTo(fitted * MIN_ZOOM, 3);
  fromParent({ t: 'zoom', scale: 2 });
  expect(parseFloat(page.style.width)).toBeCloseTo(fitted * 2, 3);
  expect(parseFloat(page.style.height) / parseFloat(page.style.width)).toBeCloseTo(792 / 612, 3);
});

test('a 40-page paper renders only pages within a screen and releases those beyond three', () => {
  const screen = 800;
  const pageHeight = 1000;
  // Scrolled so page 20 (index 19) sits at the top of the screen.
  const scrolled = 19 * pageHeight;
  const rects = Array.from({ length: 40 }, (_, i) => ({
    top: i * pageHeight - scrolled, bottom: (i + 1) * pageHeight - scrolled,
  }));
  const plan = planPages(rects, screen);
  // Within one screen above (-800) and one below (1600) the visible one.
  expect(plan.render).toEqual([18, 19, 20]);
  for (const i of plan.release) {
    const r = rects[i]!;
    expect(r.bottom < -3 * screen || r.top > 4 * screen).toBe(true);
  }
  expect(plan.release).toContain(0);
  expect(plan.release).toContain(39);
  expect(plan.release).not.toContain(16);
  expect(plan.release).not.toContain(22);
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

// Canvas memory measured at allocation, for device stories of the PDF viewer.
// The viewer's own `canvasMib` is sampled after a drawing is installed and
// the old one freed, so it never sees the moment both are held. This counts
// every canvas, attached or not, from the moment a dimension is set.
import type { Frame } from 'playwright';

/** The most bytes the viewer's page canvases may hold together on the
 *  operator's iPhone (393x852 at 3x): four caps installed and one drawing in flight, at 4,520,286
 *  pixels a cap and 4 bytes a pixel. Written out, not read from the viewer,
 *  so raising the viewer's limits fails a story. */
export const CANVAS_BYTES_BOUND = 90405720;
/** One page's cap on that iPhone, in pixels, written out for the same reason. */
export const PAGE_PIXELS_BOUND = 4520286;

/** An `initScript`: it runs in every frame, the viewer's included. It pins
 *  `screen` to the operator's iPhone, 393x852 CSS px (iOS keeps `screen`
 *  fixed across a rotation, so it stays pinned while a story resizes the
 *  viewport), and keeps, per canvas, its current
 *  `width * height * 4`, their running total and its high-water mark on
 *  `window.__canvasPeak`. */
export function trackCanvasPeak(): void {
  const screenSize = { width: 393, height: 852 };
  for (const name of ['width', 'height', 'availWidth', 'availHeight'] as const) {
    Object.defineProperty(Screen.prototype, name, {
      get: () => (name.endsWith('idth') ? screenSize.width : screenSize.height), configurable: true,
    });
  }
  const w = window as unknown as { __canvasPeak: number; __canvasTotal: number };
  w.__canvasPeak = 0;
  w.__canvasTotal = 0;
  const bytes = new WeakMap<HTMLCanvasElement, number>();
  const proto = HTMLCanvasElement.prototype;
  for (const name of ['width', 'height'] as const) {
    const was = Object.getOwnPropertyDescriptor(proto, name)!;
    Object.defineProperty(proto, name, {
      configurable: true,
      get: was.get,
      set(this: HTMLCanvasElement, v: number) {
        was.set!.call(this, v);
        // A canvas created without dimensions is 300x150 until one is set;
        // it is counted from the first assignment.
        const now = this.width * this.height * 4;
        w.__canvasTotal += now - (bytes.get(this) ?? 0);
        bytes.set(this, now);
        w.__canvasPeak = Math.max(w.__canvasPeak, w.__canvasTotal);
      },
    });
  }
}

/** The high-water mark of canvas bytes in `f`, and the pixels of every live
 *  canvas in its document. */
export async function canvasPeak(f: Frame): Promise<{ peak: number; live: number[] }> {
  return await f.evaluate(() => ({
    peak: (window as unknown as { __canvasPeak: number }).__canvasPeak,
    live: [...document.querySelectorAll('canvas')].filter((c) => c.width > 0).map((c) => c.width * c.height),
  }));
}

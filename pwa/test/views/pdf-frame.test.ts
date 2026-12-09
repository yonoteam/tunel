// @vitest-environment jsdom
// The parent's half of the in-app PDF viewer. The frame is an opaque origin,
// so the parent fetches the PDF and hands the bytes over, and only after the
// viewer in that frame says it is ready. The viewer's own half is tested in
// `pdf-viewer-protocol.test.ts`.
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { mountPdfFrame, releaseDetachedPdfFrames } from '../../src/views/pdf-frame.js';
import { LOADING } from '../../src/views/parts.js';

let fetched: string[] = [];
let answer: () => Promise<Response>;
const realFetch = globalThis.fetch;

beforeEach(() => {
  document.body.replaceChildren();
  fetched = [];
  answer = async () => new Response(new Uint8Array([0x25, 0x50, 0x44, 0x46]), { status: 200 });
  globalThis.fetch = ((input: RequestInfo | URL) => {
    fetched.push(String(input));
    return answer();
  }) as typeof fetch;
});

afterEach(() => {
  globalThis.fetch = realFetch;
});

function slot(): HTMLElement {
  const s = document.createElement('div');
  document.body.appendChild(s);
  return s;
}

function from(source: Window | null, data: unknown): void {
  window.dispatchEvent(new MessageEvent('message', { data, source }));
}

/** Let the fetch and its body settle. Counts microtask turns, not time. */
async function settled(): Promise<void> {
  for (let i = 0; i < 20; i += 1) await Promise.resolve();
}

function frameIn(s: HTMLElement): HTMLIFrameElement {
  return s.querySelector('iframe[data-pdf-frame]') as HTMLIFrameElement;
}

describe('the word over the viewer', () => {
  const wait = (s: HTMLElement) => s.querySelector('[data-pdf-loading]');

  it('says Loading until the viewer says its first pages are drawn', async () => {
    const s = slot();
    mountPdfFrame(s, 'tok');
    const f = frameIn(s);
    expect(wait(s)?.textContent).toBe(LOADING);
    from(f.contentWindow, { t: 'ready' });
    await settled();
    expect(wait(s), 'a ready viewer has drawn nothing yet').not.toBe(null);
    from(window, { t: 'rendered', numPages: 1 });
    expect(wait(s), 'only the frame itself can end the wait').not.toBe(null);
    from(f.contentWindow, { t: 'rendered', numPages: 1 });
    expect(wait(s)).toBe(null);
  });

  it('is gone once the viewer fails, and with the frame', () => {
    const a = slot();
    mountPdfFrame(a, 'a', { onFailed: () => {} });
    from(frameIn(a).contentWindow, { t: 'fatal' });
    expect(wait(a)).toBe(null);
    const b = slot();
    mountPdfFrame(b, 'b')();
    expect(wait(b)).toBe(null);
  });
});

describe('mountPdfFrame', () => {
  it('frames the viewer with scripts and nothing else: no same-origin', () => {
    const s = slot();
    mountPdfFrame(s, 'tok');
    const f = frameIn(s);
    expect(f).not.toBe(null);
    expect(f.getAttribute('sandbox')).toBe('allow-scripts');
    expect(f.getAttribute('sandbox')!.split(/\s+/)).not.toContain('allow-same-origin');
    expect(f.getAttribute('src')).toBe('/pdf-viewer.html');
    // The capability goes into the frame as bytes, never as a URL it could fetch.
    expect(f.outerHTML).not.toContain('tok');
  });

  it('posts the bytes only after the frame says it is ready, and transfers them', async () => {
    const s = slot();
    mountPdfFrame(s, 'tok');
    const f = frameIn(s);
    const post = vi.spyOn(f.contentWindow!, 'postMessage');
    await settled();
    expect(fetched, 'nothing is fetched before the viewer is ready').toEqual([]);
    expect(post).not.toHaveBeenCalled();

    from(f.contentWindow, { t: 'ready' });
    await settled();
    expect(fetched).toEqual(['/preview/tok']);
    expect(post).toHaveBeenCalledTimes(1);
    const [message, target, transfer] = post.mock.calls[0]! as unknown as [
      { t: string; bytes: ArrayBuffer }, string, ArrayBuffer[],
    ];
    expect(message.t).toBe('pdf');
    expect(target, 'an opaque origin has no name to target').toBe('*');
    expect(transfer).toEqual([message.bytes]);
  });

  it('ignores a ready from any other window', async () => {
    const s = slot();
    mountPdfFrame(s, 'tok');
    const f = frameIn(s);
    const post = vi.spyOn(f.contentWindow!, 'postMessage');
    from(window, { t: 'ready' });
    from(null, { t: 'ready' });
    const other = slot();
    mountPdfFrame(other, 'other');
    from(frameIn(other).contentWindow, { t: 'ready' });
    await settled();
    expect(fetched, 'only the other frame was answered').toEqual(['/preview/other']);
    expect(post).not.toHaveBeenCalled();
  });

  it('fetches once, however often the frame says ready', async () => {
    const s = slot();
    mountPdfFrame(s, 'tok');
    const f = frameIn(s);
    from(f.contentWindow, { t: 'ready' });
    from(f.contentWindow, { t: 'ready' });
    await settled();
    expect(fetched).toEqual(['/preview/tok']);
  });

  it('removes the frame and sends nothing once disposed', async () => {
    const s = slot();
    const dispose = mountPdfFrame(s, 'tok');
    const f = frameIn(s);
    const win = f.contentWindow!;
    dispose();
    expect(frameIn(s)).toBe(null);
    from(win, { t: 'ready' });
    await settled();
    expect(fetched).toEqual([]);
  });

  it('reports a fatal viewer, a refused fetch and a fetch that throws', async () => {
    for (const [what, act] of [
      ['fatal', (w: Window) => from(w, { t: 'fatal' })],
      ['404', (w: Window) => { answer = async () => new Response('', { status: 404 }); from(w, { t: 'ready' }); }],
      ['throws', (w: Window) => { answer = async () => { throw new TypeError('offline'); }; from(w, { t: 'ready' }); }],
    ] as const) {
      const s = slot();
      const failed = vi.fn();
      mountPdfFrame(s, 'tok', { onFailed: failed });
      act(frameIn(s).contentWindow!);
      await settled();
      expect(failed, what).toHaveBeenCalledTimes(1);
    }
  });

  it('does not report the failure of a frame no longer shown', async () => {
    const s = slot();
    const failed = vi.fn();
    const dispose = mountPdfFrame(s, 'tok', { onFailed: failed });
    const win = frameIn(s).contentWindow!;
    dispose();
    from(win, { t: 'fatal' });
    await settled();
    expect(failed).not.toHaveBeenCalled();
  });

  it('lets go of a frame taken off screen with its screen: no listener and no token stay', async () => {
    const added: EventListenerOrEventListenerObject[] = [];
    const removed: EventListenerOrEventListenerObject[] = [];
    const realAdd = window.addEventListener.bind(window);
    const realRemove = window.removeEventListener.bind(window);
    const add = vi.spyOn(window, 'addEventListener').mockImplementation(function (this: Window, type: string, l: EventListenerOrEventListenerObject, o?: unknown) {
      if (type === 'message') added.push(l);
      return realAdd(type, l, o as AddEventListenerOptions);
    } as typeof window.addEventListener);
    const remove = vi.spyOn(window, 'removeEventListener').mockImplementation(function (this: Window, type: string, l: EventListenerOrEventListenerObject, o?: unknown) {
      if (type === 'message') removed.push(l);
      return realRemove(type, l, o as EventListenerOptions);
    } as typeof window.removeEventListener);
    try {
      const s = slot();
      mountPdfFrame(s, 'tok');
      const win = frameIn(s).contentWindow!;
      expect(added).toHaveLength(1);
      // The screen is replaced without disposing the frame.
      s.remove();
      releaseDetachedPdfFrames();
      expect(removed, 'the listener is removed').toEqual(added);
      from(win, { t: 'ready' });
      await settled();
      expect(fetched).toEqual([]);
    } finally {
      add.mockRestore();
      remove.mockRestore();
    }
  });
});

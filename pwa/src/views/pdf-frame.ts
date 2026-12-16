/** The app's half of the in-app PDF viewer.
 *
 *  The viewer (`/pdf-viewer.html`, pdf.js) runs in a frame sandboxed with
 *  `allow-scripts` alone, so it is an opaque origin: it cannot reach the
 *  app's storage, and its own policy lets it fetch nothing. The app fetches
 *  the PDF from its preview capability (same origin, so `connect-src 'self'`
 *  allows it, and the service worker leaves `/preview/` alone) and transfers
 *  the bytes into the frame. The capability itself never enters the frame.
 *
 *  Protocol (`src/pdf-viewer/viewer.ts`): the viewer says `{t:'ready'}` once
 *  pdf.js has loaded, then takes `{t:'pdf', bytes}`, says `{t:'rendered'}`
 *  once its first pages are drawn, and says `{t:'fatal'}` when it cannot show
 *  the document. The word Loading is over the frame until `rendered`. Its
 *  `pinch` and `did` messages go to the diagnostics recorder. Only messages
 *  from this frame's own window count: any other window may post to the app. */

import { noteDiagnosticPdf, noteDiagnosticPdfViewer } from '../diagnostics/sources.js';
import { LOADING } from './parts.js';

export const PDF_VIEWER_SRC = '/pdf-viewer.html';

export interface PdfFrameOptions {
  /** The document could not be fetched or drawn. Not called once disposed. */
  onFailed?(): void;
}

/* Frames still listening. A frame taken off screen with the screen around
 * it, rather than disposed, is let go by `releaseDetachedPdfFrames`. */
const live = new Map<HTMLIFrameElement, () => void>();

/** Dispose every frame no longer in the document: its message listener and
 *  the token it holds go with it. The app calls this after each draw, since
 *  a draw that replaces a screen does not dispose what the screen held. */
export function releaseDetachedPdfFrames(): void {
  for (const [f, release] of [...live]) if (!f.isConnected) release();
}

export function mountPdfFrame(slot: HTMLElement, token: string, opts: PdfFrameOptions = {}): () => void {
  releaseDetachedPdfFrames();
  const frame = document.createElement('iframe');
  frame.className = 'pdf-frame';
  frame.setAttribute('data-pdf-frame', '');
  // Scripts only. With `allow-same-origin` as well, the viewer would run as
  // the app, with its keys, and a PDF that broke pdf.js would have them.
  frame.setAttribute('sandbox', 'allow-scripts');
  frame.setAttribute('title', 'PDF');
  frame.setAttribute('src', PDF_VIEWER_SRC);

  let disposed = false;
  let asked = false;
  const fail = (): void => {
    if (!disposed) opts.onFailed?.();
  };
  const onMessage = (e: MessageEvent): void => {
    if (disposed) return;
    // A frame taken off screen by a redraw that did not dispose it lets go
    // here, at its next message.
    if (!frame.isConnected) { dispose(); return; }
    if (e.source === null || e.source !== frame.contentWindow) return;
    const t = (e.data as { t?: unknown } | null)?.t;
    if (t === 'rendered') { wait.remove(); noteDiagnosticPdf(frame.ownerDocument, t); return; }
    if (t === 'fatal') { wait.remove(); fail(); noteDiagnosticPdf(frame.ownerDocument, t); return; }
    if (t === 'pinch' || t === 'did') { noteDiagnosticPdfViewer(frame, e.data); return; }
    if (t !== 'ready' || asked) return;
    asked = true;
    noteDiagnosticPdf(frame.ownerDocument, t);
    void (async () => {
      try {
        const res = await fetch(`/preview/${token}`);
        if (!res.ok) throw new Error(`preview answered ${res.status}`);
        const bytes = await res.arrayBuffer();
        const win = frame.contentWindow;
        if (disposed || !win) return;
        win.postMessage({ t: 'pdf', bytes }, '*', [bytes]);
      } catch {
        fail();
      }
    })();
  };
  const dispose = (): void => {
    if (disposed) return;
    disposed = true;
    live.delete(frame);
    window.removeEventListener('message', onMessage);
    frame.remove();
    wait.remove();
  };
  live.set(frame, dispose);
  // Listen before the frame can load, so its first `ready` is not missed.
  window.addEventListener('message', onMessage);
  slot.appendChild(frame);
  const wait = document.createElement('div');
  wait.className = 'pdf-loading';
  wait.setAttribute('data-pdf-loading', '');
  wait.setAttribute('role', 'status');
  wait.textContent = LOADING;
  slot.appendChild(wait);
  return dispose;
}

const shown = new WeakMap<HTMLElement, { token: string; dispose(): void }>();

/** Show the document behind `token` in `slot`, keeping the frame already
 *  there for the same token: a redraw must not reload the viewer or lose
 *  its scroll position and zoom. */
export function syncPdfFrame(slot: HTMLElement, token: string, onFailed: (token: string) => void): void {
  const here = shown.get(slot);
  if (here && here.token === token && slot.querySelector(':scope > [data-pdf-frame]')) return;
  clearPdfFrame(slot);
  slot.replaceChildren();
  shown.set(slot, { token, dispose: mountPdfFrame(slot, token, { onFailed: () => onFailed(token) }) });
}

export function clearPdfFrame(slot: HTMLElement): void {
  shown.get(slot)?.dispose();
  shown.delete(slot);
}

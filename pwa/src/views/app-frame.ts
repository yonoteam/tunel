import { el, dismissible, wordSwitch } from './parts.js';
import {
  APP_MANIFEST, clearReader, renderReaderInto, type FileSpanView, type ReaderHandlers,
} from './files.js';
import { APP_REFUSAL_SENTENCE, commandWord, refusalReason } from '../model/refusals.js';
import type { AppScreenState, AppSourceState } from '../model/types.js';
import type { Handlers } from './types.js';

/** What the app screen asks for: Back, the App switch turned off (the source)
 *  and on (the app again), and the reader's own asks while the source is
 *  shown. */
export type AppFrameHandlers =
  Required<Pick<Handlers, 'onCloseApp' | 'onOpenAppSource' | 'onCloseAppSource'>> & ReaderHandlers;

/** The public ports an app can be framed on, mirroring `proto::app::APP_PORTS`
 *  (`crates/proto/src/app.rs`). A test reads the Rust range so the two cannot
 *  drift. */
export const APP_PORT_LO = 8600;
export const APP_PORT_HI = 8799;

/** What the app's frame may do, exactly. `allow-same-origin` grants the app
 *  its **own** origin — a different port, so never tunel's, where the device
 *  keys live — and `allow-top-navigation` is never in the set: an app cannot
 *  take the page away from the back bar. */
export const APP_SANDBOX =
  'allow-scripts allow-same-origin allow-forms allow-popups allow-modals allow-downloads';

/** The App switch's one word. The operator: "a toggle … only for those files
 *  that can actually be app" — so it lives on this screen and nowhere else. */
const APP_SWITCH = 'App';

/** The words on this screen. Each says what happened and what to do. */
const NOT_FRAMABLE = "This app's address is not one tunel opens.";
const UNANSWERED = 'The app did not answer. Try again.';

/** Whether `origin` is one the phone frames an app on: `https`, on the host
 *  this page was loaded from, on a port inside the app range, and never this
 *  page's own origin. Anything else gets no frame — above all tunel's own
 *  origin, where the sandbox's `allow-same-origin` would hand the app the
 *  device's keys. `origin` must be an origin and nothing more: a path or a
 *  query would be a URL the answer smuggled in. */
export function isFramableAppOrigin(origin: string, here: string): boolean {
  let u: URL;
  let h: URL;
  try {
    u = new URL(origin);
    h = new URL(here);
  } catch {
    return false;
  }
  if (u.protocol !== 'https:') return false;
  if (u.origin !== origin) return false;
  if (u.hostname !== h.hostname) return false;
  if (u.port === '') return false;
  const port = Number(u.port);
  if (!Number.isInteger(port) || port < APP_PORT_LO || port > APP_PORT_HI) return false;
  return u.origin !== h.origin;
}

/** The name at the end of a path; `~` for the session's own root. */
function leaf(path: string): string {
  const name = path.slice(path.lastIndexOf('/') + 1);
  return name === '' ? '~' : name;
}

/** What the app is called before its own name arrives: the page's file name,
 *  or, for a manifest tapped, the folder it makes an app. */
function appLabel(path: string): string {
  const name = leaf(path);
  if (name !== APP_MANIFEST) return name;
  const cut = path.lastIndexOf('/');
  return cut === -1 ? '~' : leaf(path.slice(0, cut));
}

/** How many times the source's red line has appeared since the page loaded, so a
 *  dismissal belongs to that appearance — no nonce reaches this screen for a
 *  read, which is the explorer's reason for the same counter. */
let sourceErrorAttempts = 0;

/** What the body is showing, as one word plus the key that identifies this
 *  appearance of it. The key is what a dismissal is remembered by, and what
 *  lets a redraw of the same thing leave the node alone. */
type BodyState =
  | { readonly kind: 'frame'; readonly origin: string }
  | { readonly kind: 'line'; readonly state: string; readonly key: string; readonly text: string; readonly halt: boolean }
  | { readonly kind: 'nothing' };

function bodyState(view: AppScreenState, here: string): BodyState {
  const label = view.name ?? appLabel(view.path);
  if (view.refused !== undefined) {
    if (view.refused.reason === 'superseded') return { kind: 'nothing' };
    const template = APP_REFUSAL_SENTENCE[view.refused.reason];
    const detail = view.refused.detail ?? '';
    // A sentence with a slot takes the detail in it; `start-failed` has none,
    // and shows a detail after itself only when one came.
    const sentence = template.includes('{detail}')
      ? template.replace('{detail}', detail)
      : detail === '' ? template : `${template} ${detail}`;
    return {
      kind: 'line', state: 'refused', halt: true, text: sentence,
      key: `app-refused:${view.screen}:${view.openNonce}:${view.refused.reason}`,
    };
  }
  if (view.boundary !== undefined) {
    // The landing's own sentence for the reason, as a continuation of "the
    // command was refused because…", which is how those sentences are written.
    const why = refusalReason(view.boundary) ?? 'it could not be read at all';
    return {
      kind: 'line', state: 'boundary', halt: true,
      text: `${commandWord('open_app') ?? 'Open app'} was refused because ${why}.`,
      key: `app-boundary:${view.screen}:${view.openNonce}:${view.boundary}`,
    };
  }
  if (view.unanswered === true) {
    return {
      kind: 'line', state: 'unanswered', halt: true, text: UNANSWERED,
      key: `app-unanswered:${view.screen}:${view.openNonce}`,
    };
  }
  if (view.origin !== undefined) {
    if (!isFramableAppOrigin(view.origin, here)) {
      return {
        kind: 'line', state: 'not-framable', halt: true, text: NOT_FRAMABLE,
        key: `app-not-framable:${view.screen}:${view.origin}`,
      };
    }
    return { kind: 'frame', origin: view.origin };
  }
  return {
    kind: 'line', state: 'pending', halt: false, text: `Starting ${label}…`,
    key: `app-pending:${view.screen}`,
  };
}

/** One app, framed on its own origin under a back bar, with the App switch at
 *  the bar's right.
 *
 *  Takes the root and reuses what it drew, as `renderPreview` does and for its
 *  reason: the app re-renders on every frame the link delivers, and a rebuilt
 *  `<iframe>` would reload the app — losing whatever the operator was doing in
 *  it — several times a minute. The frame node is kept, and its `src` is
 *  assigned again only when `generation` moves (the process was started
 *  afresh) or the origin changes.
 *
 *  **The switch, off, hides the app; it never removes it.** The reader is
 *  drawn in a sibling of the app's shell and the shell is `hidden`, so the
 *  frame, its `src` and the document inside it are exactly where they were
 *  when the switch, on again, shows them. The bar — Back, the title, the
 *  switch — is one node that moves to the top of whichever column is shown,
 *  so there is only ever one Back and one switch, both on screen.
 *
 *  `here` is the page's own address, a parameter so a test can state one. */
export function renderAppFrame(
  root: HTMLElement, view: AppScreenState, h: AppFrameHandlers,
  here: string = location.href,
): void {
  // A different screen is a different app: nothing drawn for the last one is
  // worth keeping. The same screen re-rendered — a heartbeat, a reopen —
  // keeps everything.
  let shell = root.firstElementChild as HTMLElement | null;
  const fresh = !shell
    || shell.getAttribute('data-app-shell') === null
    || shell.getAttribute('data-app-screen') !== view.screen;

  if (fresh) {
    // A screen change rather than a redraw: whatever was here is the explorer
    // or the preview this app was opened from, or another app screen.
    root.replaceChildren();
    shell = el('div', { className: 'files-column' });
    shell.setAttribute('data-app-shell', '');
    shell.setAttribute('data-app-screen', view.screen);

    const nav = el('div', { className: 'filesnav' });
    nav.setAttribute('data-app-bar', '');
    const back = el('button', { className: 'back-btn' }, '‹ Back');
    back.setAttribute('type', 'button');
    back.setAttribute('data-app-back', '');
    nav.appendChild(back);
    const title = el('div', { className: 'filestitle' });
    title.setAttribute('data-app-title', '');
    nav.appendChild(title);
    // The one control at the right: the App switch. The operator: "I think a
    // toggle is better than a button. And I think the better experience is to
    // open the app first with the toggle on. And then if you turn it off, then
    // it shows the source."
    const slot = el('div', { className: 'source-slot' });
    slot.appendChild(wordSwitch(APP_SWITCH, 'data-app-switch'));
    nav.appendChild(slot);
    shell.appendChild(nav);

    shell.appendChild(el('div', { className: 'app-body' }));
    root.appendChild(shell);
  }

  const s = shell!;
  const bar = root.querySelector('[data-app-bar]') as HTMLElement;
  // The app's name over the app; the file's name over its source.
  (bar.querySelector('[data-app-title]') as HTMLElement).textContent =
    view.source !== undefined ? leaf(view.path) : view.name ?? appLabel(view.path);
  // Re-pointed every render, by assignment, so one handler is ever attached.
  // Back leaves the app whichever way the switch is: it stops the app and
  // returns to where it was opened from.
  (bar.querySelector('[data-app-back]') as HTMLElement).onclick = () => h.onCloseApp();
  const sw = bar.querySelector('[data-app-switch]') as HTMLInputElement;
  // **The state's word, never the tap.** On while no source is shown. Written
  // on every render, and put straight back in the handler: a native checkbox
  // moves the moment it is tapped, and left there it would draw a screen this
  // is not — a source that was asked for and not shown, say.
  const on = view.source === undefined;
  if (sw.checked !== on) sw.checked = on;
  sw.onchange = () => {
    const asked = sw.checked;
    sw.checked = on;
    if (asked) h.onCloseAppSource();
    else h.onOpenAppSource();
  };

  drawBody(s.querySelector('.app-body') as HTMLElement, view, here);
  drawSource(root, s, bar, view, h);
}

/** The frame, or the one line that stands in for it. */
function drawBody(body: HTMLElement, view: AppScreenState, here: string): void {
  const want = bodyState(view, here);

  if (want.kind === 'frame') {
    let frame = body.querySelector('iframe[data-app-frame]') as HTMLIFrameElement | null;
    if (!frame) {
      body.replaceChildren();
      body.removeAttribute('data-app-drawn');
      frame = document.createElement('iframe');
      frame.setAttribute('data-app-frame', '');
      frame.className = 'app-frame';
      body.appendChild(frame);
    }
    frame.title = view.name ?? appLabel(view.path);
    // **Before `src`, always.** A sandbox applies at the frame's next
    // navigation, so the set has to be in place when the first one starts.
    if (frame.getAttribute('sandbox') !== APP_SANDBOX) frame.setAttribute('sandbox', APP_SANDBOX);
    const src = `${want.origin}/`;
    const generation = String(view.generation);
    if (frame.getAttribute('data-app-generation') !== generation || frame.getAttribute('src') !== src) {
      frame.setAttribute('data-app-generation', generation);
      // Assigned, not compared: the same URL assigned again is a reload, which
      // is exactly what a freshly started process needs.
      frame.src = src;
    }
    return;
  }

  if (want.kind === 'nothing') {
    if (body.getAttribute('data-app-drawn') !== 'nothing') {
      body.replaceChildren();
      body.setAttribute('data-app-drawn', 'nothing');
    }
    return;
  }

  // One line. Left alone while it is the same appearance of the same thing —
  // rebuilding a live region every render re-announces it, and a red line the
  // operator dismissed must stay dismissed.
  if (body.getAttribute('data-app-drawn') === want.key) return;
  body.replaceChildren();
  body.setAttribute('data-app-drawn', want.key);
  const line = el('div', { className: `statusbanner app-status ${want.halt ? 'is-halt' : 'is-pending'}` });
  line.setAttribute('data-app-status', '');
  line.setAttribute('data-app-state', want.state);
  line.setAttribute('role', 'status');
  const words = el('span', { className: 's-main' }, want.text);
  line.appendChild(words);
  if (!want.halt) {
    body.appendChild(line);
    return;
  }
  // Red, so it carries the ×, keyed by this appearance.
  if (dismissible(line, want.key)) body.appendChild(line);
}

/** What the reader is handed before the first window has come back: a span
 *  with nothing in it, which the reader draws as its own waiting line. */
function waitingSpan(path: string): FileSpanView {
  return { path, total: 0, windows: [], prefix: [], deadTop: false, deadBottom: false, loading: true };
}

/** Puts the bar at the top of `column`, if it is not there already. Moving a
 *  focused control blurs it, so focus is handed back to the same node. */
function seatBar(bar: HTMLElement, column: HTMLElement): void {
  if (bar.parentElement === column) return;
  const focused = document.activeElement instanceof HTMLElement && bar.contains(document.activeElement)
    ? document.activeElement : null;
  column.prepend(bar);
  focused?.focus();
}

/** The source, with the switch off: drawn while `view.source` is set, in a
 *  sibling of the app's shell, which is hidden meanwhile and shown again —
 *  untouched — when the switch is on again. The bar moves with what is shown.
 *  Built once per opening and reused across redraws, for the reader's sake:
 *  it keeps the operator's scroll position on its own node. */
function drawSource(
  root: HTMLElement, shell: HTMLElement, bar: HTMLElement, view: AppScreenState, h: AppFrameHandlers,
): void {
  let pane = root.querySelector(':scope > [data-app-source-pane]') as HTMLElement | null;
  const src: AppSourceState | undefined = view.source;
  if (src === undefined) {
    seatBar(bar, shell);
    if (pane) {
      clearReader(pane);
      pane.remove();
    }
    shell.hidden = false;
    return;
  }
  if (!shell.hidden) shell.hidden = true;

  if (!pane) {
    pane = el('div', { className: 'files-column' });
    pane.setAttribute('data-app-source-pane', '');
    pane.appendChild(el('div', { className: 'hint-slot' }));
    pane.appendChild(el('div', { className: 'reader-slot' }));
    root.appendChild(pane);
  }
  seatBar(bar, pane);

  // A read that produced nothing, or an answer that could not be read: red,
  // so it carries the ×, numbered per appearance and left alone while it is
  // the same one.
  const hint = pane.querySelector('.hint-slot') as HTMLElement;
  if (src.error === undefined) {
    if (hint.firstChild) hint.replaceChildren();
    hint.removeAttribute('data-error-attempt');
    hint.removeAttribute('data-drawn');
  } else {
    let attempt = hint.getAttribute('data-error-attempt');
    if (attempt === null) {
      attempt = String(++sourceErrorAttempts);
      hint.setAttribute('data-error-attempt', attempt);
    }
    const key = `app-source-error:${view.screen}:${attempt}:${src.error}`;
    if (hint.getAttribute('data-drawn') !== key) {
      hint.replaceChildren();
      hint.setAttribute('data-drawn', key);
      const line = el('div', { className: 'hint is-halt' });
      line.setAttribute('data-app-source-error', '');
      line.setAttribute('role', 'status');
      line.style.display = 'flex';
      line.style.alignItems = 'flex-start';
      const words = el('span', {}, src.error);
      words.style.flex = '1';
      line.appendChild(words);
      if (dismissible(line, key)) hint.appendChild(line);
    }
  }

  const slot = pane.querySelector('.reader-slot') as HTMLElement;
  if (src.file !== undefined) renderReaderInto(slot, view.modelId, src.file, h);
  else if (src.loading === true) renderReaderInto(slot, view.modelId, waitingSpan(view.path), h);
  else clearReader(slot);
}

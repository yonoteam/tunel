import { backLabel, el, dismissible, wordSwitch } from './parts.js';
import {
  APP_MANIFEST, clearReader, renderReaderInto, tooLargeLine, type FileSpanView, type ReaderHandlers,
} from './files.js';
import {
  clearEditor, editorIn, renderEditorBody, syncRightSlot,
  type EditorScreenHandlers, type EditorScreenView,
} from './editor-screen.js';
import { APP_REFUSAL_SENTENCE, commandWord, refusalReason } from '../model/refusals.js';
import type { AppScreenState, AppSourceState } from '../model/types.js';
import type { Handlers } from './types.js';

/** The App switch reports through `onEditorSwitch`: on shows the app, off
 *  shows its file in the editor. */
export type AppFrameHandlers =
  Required<Pick<Handlers, 'onCloseApp'>> & ReaderHandlers & EditorScreenHandlers;

/** The app port range equals `proto::app::APP_PORTS` in
 *  `crates/proto/src/app.rs`. A test compares the two ranges. */
export const APP_PORT_LO = 8600;
export const APP_PORT_HI = 8799;

/** The `allow-same-origin` permission grants the app its separate port's origin,
 *  never tunel's origin containing the device keys. Excluding
 *  `allow-top-navigation` prevents the app from replacing the back bar. */
export const APP_SANDBOX =
  'allow-scripts allow-same-origin allow-forms allow-popups allow-modals allow-downloads';

/** Show the App switch only for files that can open as apps. */
const APP_SWITCH = 'App';

const NOT_FRAMABLE = "This app's address is not one tunel opens.";
const UNANSWERED = 'The app did not answer. Try again.';

/** The origin check rejects tunel's own origin: `allow-same-origin` would expose the device keys.
 *  Require an origin without a path or query so an answer cannot select an
 *  arbitrary URL within an otherwise permitted origin. */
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

/** The path label uses `~` for the session's root. */
function leaf(path: string): string {
  const name = path.slice(path.lastIndexOf('/') + 1);
  return name === '' ? '~' : name;
}

/** The app label uses the file or manifest folder name until the app reports its name. */
function appLabel(path: string): string {
  const name = leaf(path);
  if (name !== APP_MANIFEST) return name;
  const cut = path.lastIndexOf('/');
  return cut === -1 ? '~' : leaf(path.slice(0, cut));
}

/** Reads expose no nonce here. Count error appearances so dismissing one does
 *  not hide a later error. */
let sourceErrorAttempts = 0;

/** The line key identifies an appearance for dismissal and DOM reuse. */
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
    // The `start-failed` template has no placeholder. Append its detail instead.
    const sentence = template.includes('{detail}')
      ? template.replace('{detail}', detail)
      : detail === '' ? template : `${template} ${detail}`;
    return {
      kind: 'line', state: 'refused', halt: true, text: sentence,
      key: `app-refused:${view.screen}:${view.openNonce}:${view.refused.reason}`,
    };
  }
  if (view.boundary !== undefined) {
    // Refusal sentences are written to follow "the command was refused because…".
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

/** The app frame renderer reuses the frame across link events to preserve the operator's work. Assign
 *  `src` again only when the process generation or origin changes.
 *
 *  Showing source hides the app shell without removing its frame or document.
 *  Move the single navigation bar between the app and source columns so Back
 *  and the switch remain visible without duplication.
 *
 *  The `here` parameter supplies the page address for origin checks in tests. */
export function renderAppFrame(
  root: HTMLElement, view: AppScreenState, h: AppFrameHandlers,
  here: string = location.href, editor?: EditorScreenView,
): void {
  // Reopens and heartbeats retain the screen id and must preserve its DOM.
  let shell = root.firstElementChild as HTMLElement | null;
  const fresh = !shell
    || shell.getAttribute('data-app-shell') === null
    || shell.getAttribute('data-app-screen') !== view.screen;

  if (fresh) {
    clearEditor(root);
    root.replaceChildren();
    shell = el('div', { className: 'files-column' });
    shell.setAttribute('data-app-shell', '');
    shell.setAttribute('data-app-screen', view.screen);

    const nav = el('div', { className: 'filesnav' });
    nav.setAttribute('data-app-bar', '');
    const back = el('button', { className: 'back-btn' });
    back.replaceChildren(backLabel('Back'));
    back.setAttribute('type', 'button');
    back.setAttribute('data-app-back', '');
    nav.appendChild(back);
    const title = el('div', { className: 'filestitle' });
    title.setAttribute('data-app-title', '');
    nav.appendChild(title);
    // Use a switch to choose between the app and its source. Open on the app
    // with the switch on. Turning it off shows source.
    const slot = el('div', { className: 'source-slot' });
    slot.appendChild(wordSwitch(APP_SWITCH, 'data-app-switch'));
    nav.appendChild(slot);
    shell.appendChild(nav);

    shell.appendChild(el('div', { className: 'app-body' }));
    root.appendChild(shell);
  }

  const s = shell!;
  const bar = root.querySelector('[data-app-bar]') as HTMLElement;
  // The app's own file in the editor, with the switch off.
  const source = editor !== undefined && !editor.rendered && editor.modelId === view.modelId
    && editor.path === view.path ? editor : undefined;
  const sourceShown = source !== undefined || view.source !== undefined;
  (bar.querySelector('[data-app-title]') as HTMLElement).textContent =
    sourceShown ? leaf(view.path) : view.name ?? appLabel(view.path);
  // Assignment replaces the handler on redraw. Back stops the app and returns
  // to its opener from both the app and source views.
  (bar.querySelector('[data-app-back]') as HTMLElement).onclick = () => h.onCloseApp();
  // The checked state follows the model, never the tap. While the source
  // has changes, Undo takes the switch's place.
  const slot = bar.querySelector('.source-slot') as HTMLElement;
  syncRightSlot(slot, bar.querySelector('[data-app-switch]') as HTMLInputElement, {
    switchable: true, on: !sourceShown, dirty: source?.doc.dirty === true,
    onSwitch: (on) => h.onEditorSwitch(on),
    onUndo: () => { editorIn(root, view.modelId, view.path)?.undo(); },
  });

  drawBody(s.querySelector('.app-body') as HTMLElement, view, here);
  drawSource(root, s, bar, view, h, source);
}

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
    // Set the sandbox before `src`: its permissions apply at navigation time.
    if (frame.getAttribute('sandbox') !== APP_SANDBOX) frame.setAttribute('sandbox', APP_SANDBOX);
    const src = `${want.origin}/`;
    const generation = String(view.generation);
    if (frame.getAttribute('data-app-generation') !== generation || frame.getAttribute('src') !== src) {
      frame.setAttribute('data-app-generation', generation);
      // A new process generation requires a reload even at the same URL.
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

  // Reuse each status appearance to avoid repeated live-region announcements
  // and preserve dismissal across redraws.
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
  if (dismissible(line, want.key)) body.appendChild(line);
}

/** An empty loading span makes the reader display its waiting line. */
function waitingSpan(path: string): FileSpanView {
  return { path, total: 0, windows: [], prefix: [], deadTop: false, deadBottom: false, loading: true };
}

/** Moving a focused control blurs it. Restore focus after moving the bar. */
function seatBar(bar: HTMLElement, column: HTMLElement): void {
  if (bar.parentElement === column) return;
  const focused = document.activeElement instanceof HTMLElement && bar.contains(document.activeElement)
    ? document.activeElement : null;
  column.prepend(bar);
  focused?.focus();
}

/** The source pane holds the app's file in the editor, or, for a file the
 *  editor would not take, in today's reader. It is a sibling of the hidden
 *  app shell, which stays intact so the app keeps its state. */
function drawSource(
  root: HTMLElement, shell: HTMLElement, bar: HTMLElement, view: AppScreenState, h: AppFrameHandlers,
  editor: EditorScreenView | undefined,
): void {
  let pane = root.querySelector(':scope > [data-app-source-pane]') as HTMLElement | null;
  const src: AppSourceState | undefined = view.source;
  const kind = editor !== undefined ? 'editor' : src !== undefined ? 'reader' : null;
  if (pane && pane.getAttribute('data-app-source-pane') !== kind) {
    clearEditor(pane);
    for (const slot of pane.querySelectorAll('.reader-slot')) clearReader(slot as HTMLElement);
    if (bar.parentElement === pane) seatBar(bar, shell);
    pane.remove();
    pane = null;
  }
  if (kind === null) {
    seatBar(bar, shell);
    shell.hidden = false;
    return;
  }
  if (!shell.hidden) shell.hidden = true;

  if (!pane) {
    pane = el('div', { className: 'files-column' });
    pane.setAttribute('data-app-source-pane', kind);
    if (kind === 'reader') {
      pane.appendChild(el('div', { className: 'hint-slot' }));
      pane.appendChild(el('div', { className: 'notice-slot' }));
      pane.appendChild(el('div', { className: 'reader-slot' }));
    }
    root.appendChild(pane);
  }
  seatBar(bar, pane);

  if (editor !== undefined) {
    renderEditorBody(pane, editor, h);
    return;
  }
  const reader = src!;

  // Key errors per appearance so a dismissal lasts across redraws but does
  // not suppress a later failed read or unreadable answer.
  const hint = pane.querySelector('.hint-slot') as HTMLElement;
  if (reader.error === undefined) {
    if (hint.firstChild) hint.replaceChildren();
    hint.removeAttribute('data-error-attempt');
    hint.removeAttribute('data-drawn');
  } else {
    let attempt = hint.getAttribute('data-error-attempt');
    if (attempt === null) {
      attempt = String(++sourceErrorAttempts);
      hint.setAttribute('data-error-attempt', attempt);
    }
    const key = `app-source-error:${view.screen}:${attempt}:${reader.error}`;
    if (hint.getAttribute('data-drawn') !== key) {
      hint.replaceChildren();
      hint.setAttribute('data-drawn', key);
      const line = el('div', { className: 'hint is-halt' });
      line.setAttribute('data-app-source-error', '');
      line.setAttribute('role', 'status');
      line.style.display = 'flex';
      line.style.alignItems = 'flex-start';
      const words = el('span', {}, reader.error);
      words.style.flex = '1';
      line.appendChild(words);
      if (dismissible(line, key)) hint.appendChild(line);
    }
  }
  const notice = pane.querySelector('.notice-slot') as HTMLElement;
  const large = reader.file ? tooLargeLine(reader.file) : null;
  if (large) notice.replaceChildren(large);
  else if (notice.firstChild) notice.replaceChildren();

  const slot = pane.querySelector('.reader-slot') as HTMLElement;
  if (reader.file !== undefined) renderReaderInto(slot, view.modelId, reader.file, h);
  else if (reader.loading === true) renderReaderInto(slot, view.modelId, waitingSpan(view.path), h);
  else clearReader(slot);
}

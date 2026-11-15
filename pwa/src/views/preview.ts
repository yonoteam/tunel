import { el } from './parts.js';
// One spelling of a file's size for the whole app. The explorer's row, the
// reader's refusal and this screen's path line all say "1.8 MB" the same way,
// and a second implementation here would be a second rounding rule.
import { fileSize } from './files.js';

/** One file of a resident's, shown as the document it is rather than as its
 *  bytes: a PDF.
 *
 *  `token` is the whole of what makes the document reachable — a bearer
 *  capability the server minted for this device, good inside its own window
 *  and for one file. It is not a path and it is not a session: the document's
 *  URL is built from it and from nothing else, so nothing this screen holds
 *  can widen what that URL reaches.
 *
 *  `kind` is the **server's** word for what the file turned out to be, not a
 *  guess made from the name that was tapped, and `pdf` is the only word there
 *  is: a file that is not a PDF is never answered. It arrives with the token
 *  and is absent until then, which is why a screen with neither is the waiting
 *  state rather than an empty one.
 *
 *  `total` is the size the listing row already carried, so the path line can
 *  say how big the thing being opened is before any of it has arrived — and so
 *  a refusal has a number to name.
 *
 *  `refused` is why no preview was asked for at all, in the same machine
 *  vocabulary the reader's refusals use. `unanswered` is the other outcome: a
 *  preview *was* asked for and the server never spoke. They are separate
 *  because they are separate facts — one is a decision this device made
 *  knowing the size, the other is a silence four different server-side
 *  failures all produce. */
export interface PreviewView {
  readonly modelId: string;
  readonly path: string;
  readonly total?: number;
  readonly kind?: string;
  readonly token?: string;
  readonly refused?: string;
  readonly unanswered?: boolean;
}

/** What this screen asks *this app* for: the way back, and nothing else.
 *
 *  The screen's other control is not here and could not be: it is a plain
 *  `<a>` to a document, handled by the engine rather than by this app, which
 *  is the whole reason it works. */
export interface PreviewHandlers {
  /** Back to the listing this was opened from. A return rather than a
   *  navigation: the folder underneath is still loaded, so nothing is
   *  re-fetched to show it again. */
  onClosePreview(): void;
}

/** What the operator reads while the ask is out.
 *
 *  A preview is one round trip to a server that may say nothing at all, so
 *  the wait is a state and not the absence of one: a screen holding only a
 *  back control is indistinguishable from a preview that has already failed. */
const OPENING = 'Opening…';

/** What they read when nothing came back.
 *
 *  There is no refusal shape on this wire. A server with no preview socket
 *  configured, a control plane with no worker free, a path the opener will not
 *  serve, and a descriptor handoff that failed all end the same way — a line
 *  in the operator's log on the server and silence on the phone. So this
 *  sentence claims no cause, and says only what happened and what to do. */
const NOTHING_CAME_BACK = 'Couldn’t open. Try again.';

/** Why a file was not sent for at all, in the operator's words.
 *
 *  One entry, because one refusal is producible today: this device knows the
 *  size from the listing row it was tapped on, and a file over the server's
 *  own preview ceiling is refused here rather than asked for and then answered
 *  with silence — the one outcome the wire has for it. The fallback exists for
 *  the same reason the reader's does: a word from a newer server is shown as a
 *  refusal rather than as nothing. */
function refusalSentence(word: string, total: number | undefined): string {
  if (word === 'too_large') {
    return total !== undefined
      ? `This file is ${fileSize(total)}, which is more than a preview can carry. `
        + 'Open it as text instead.'
      : 'This file is larger than a preview can carry. Open it as text instead.';
  }
  return 'This file could not be shown as a document.';
}

/** The name at the end of a path, which is what the bar's title shows. The
 *  path itself is on the line below it. */
function leaf(path: string): string {
  return path.slice(path.lastIndexOf('/') + 1);
}

/** How much of a path the line under the bar shows before it is cut. Mono at
 *  14px on a 390px screen, less the `~`, the gutters and the size — a
 *  character count rather than a measurement, as `shortDir` in `parts.ts` is,
 *  and for its reason: a view cannot measure a screen it has not been laid out
 *  on, and the CSS ellipsis below is the backstop for the cases this misses. */
const PATH_LINE_CHARS = 34;

/** A path as this line shows it: **cut in the middle, never at the end.**
 *
 *  The drawn frame is `~/drafts/design/…/state-of-play.html`, and the reason
 *  it elides that way is that both ends carry meaning — where the file sits,
 *  and which file it is. An end-clipped path loses the name, which is the half
 *  the operator came for.
 *
 *  Grows the head one whole component at a time so the cut always falls on a
 *  separator: half a directory name reads as a directory that exists. A leaf
 *  longer than the whole budget is returned with the head dropped rather than
 *  shortened — a truncated file name is a different file. */
export function previewPath(path: string): string {
  const full = `/${path}`;
  if (full.length <= PATH_LINE_CHARS) return full;
  const parts = path.split('/');
  const name = parts[parts.length - 1] ?? path;
  let head = '';
  for (const part of parts.slice(0, -1)) {
    const grown = `${head}/${part}`;
    // `/…/` plus the name is what has to fit beside the head.
    if (grown.length + 3 + name.length > PATH_LINE_CHARS) break;
    head = grown;
  }
  return `${head}/…/${name}`;
}

/** The token of a document there is to open, if there is one. A token is what
 *  the URL is built from, so nothing else can stand in for one — and a refusal
 *  outranks a token this screen may still be holding from a previous ask. Only
 *  a PDF is a document: any other kind is one nothing serves. */
function opening(view: PreviewView): string | null {
  if (view.refused !== undefined || view.unanswered === true) return null;
  if (view.kind !== 'pdf') return null;
  return view.token !== undefined && view.token !== '' ? view.token : null;
}

/** One file of a resident's, shown as a document.
 *
 *  Takes the root and reuses what it drew last time, as every other full
 *  screen here does: the app re-renders on every frame and `tunel-cp`
 *  heartbeats every few seconds, and a control rebuilt under a finger is a
 *  control that can be missed mid-tap.
 */
export function renderPreview(root: HTMLElement, view: PreviewView, h: PreviewHandlers): void {
  // A different file is a different screen: its document is somewhere else
  // and nothing drawn for the last one is worth keeping. The same file
  // re-rendered — the ordinary case, a heartbeat — keeps everything. Two
  // attributes rather than one composite, `renderFiles`'s shape: a path can
  // hold any character, so a single joined key is a key with a collision in
  // it.
  let shell = root.firstElementChild as HTMLElement | null;
  const fresh = !shell
    || shell.getAttribute('data-preview-shell') === null
    || shell.getAttribute('data-preview-model') !== view.modelId
    || shell.getAttribute('data-preview-file') !== view.path;

  if (fresh) {
    // Whatever was here is another screen — the explorer's own shell, or a
    // preview of a different file. This is the one place this function
    // replaces children, and it is a screen change rather than a redraw.
    root.replaceChildren();
    shell = el('div', { className: 'files-column' });
    shell.setAttribute('data-preview-shell', '');
    shell.setAttribute('data-preview-model', view.modelId);
    shell.setAttribute('data-preview-file', view.path);

    const nav = el('div', { className: 'filesnav' });
    const back = el('button', { className: 'back-btn' }, '‹ Files');
    back.setAttribute('data-preview-back', '');
    nav.appendChild(back);
    const title = el('div', { className: 'filestitle' });
    title.setAttribute('data-preview-title', '');
    nav.appendChild(title);
    shell.appendChild(nav);

    // The path and the size, drawn as the explorer's own path field is, but
    // as text: there is nothing to type here. A preview is opened from a row
    // that was tapped, never from a path somebody wrote.
    //
    // Two elements and not one string, because the size is the end of the line
    // and the end is what an ellipsis eats. The path shrinks and elides; the
    // size is `flex:none` and cannot be shrunk away, so a path long enough to
    // be cut takes the cut in the path rather than in the number beside it.
    const field = el('div', { className: 'field pathfield is-static' });
    field.setAttribute('data-preview-path', '');
    const glyph = el('span', { className: 'pathglyph' }, '~');
    glyph.setAttribute('aria-hidden', 'true');
    field.appendChild(glyph);
    const line = el('span', { className: 'pathtext' });
    line.setAttribute('data-preview-pathtext', '');
    field.appendChild(line);
    const size = el('span', { className: 'pathsize' });
    size.setAttribute('data-preview-size', '');
    field.appendChild(size);
    shell.appendChild(field);

    shell.appendChild(el('div', { className: 'preview-body' }));
    root.appendChild(shell);
  }

  const s = shell!;
  (s.querySelector('[data-preview-title]') as HTMLElement).textContent = leaf(view.path);
  (s.querySelector('[data-preview-pathtext]') as HTMLElement).textContent = previewPath(view.path);
  // The separator belongs to the size and goes with it: a lone `·` at the end
  // of a path is a line that lost something.
  (s.querySelector('[data-preview-size]') as HTMLElement).textContent =
    view.total !== undefined ? ` · ${fileSize(view.total)}` : '';
  (s.querySelector('[data-preview-back]') as HTMLElement).onclick = () => h.onClosePreview();

  const token = opening(view);
  const body = s.querySelector('.preview-body') as HTMLElement;
  if (token === null) {
    // The state as a word, beside the sentence rather than inside it: a test
    // that reads the state can be written once, and rewording what the
    // operator reads then costs nothing anywhere else.
    const state = view.refused !== undefined ? 'refused'
      : view.unanswered === true ? 'unanswered'
        : 'opening';
    const sentence = view.refused !== undefined ? refusalSentence(view.refused, view.total)
      : view.unanswered === true ? NOTHING_CAME_BACK
        : OPENING;
    const standing = body.querySelector('[data-preview-status]') as HTMLElement | null;
    // Left alone while it says the same thing:
    // rebuilding a live region on every frame re-announces it to a screen
    // reader while nothing has changed.
    if (standing && standing.getAttribute('data-preview-state') === state) return;
    // Otherwise the whole body goes — which is also how the Open control is
    // taken down when an answer stops being one, so a stale link cannot sit
    // under a sentence saying nothing came back.
    body.replaceChildren();
    const said = el('div', { className: 'preview-status' }, sentence);
    said.setAttribute('data-preview-status', '');
    said.setAttribute('data-preview-state', state);
    said.setAttribute('role', 'status');
    body.appendChild(said);
    return;
  }

  // **A PDF is never framed here.** On the operator's phone a framed PDF is
  // its first page and nothing more — no scroll, no zoom — because the engine
  // gives a subframe a static rendering and keeps its real viewer for a
  // document of its own. So a PDF is handed to that viewer instead, and the
  // hand-off happens the moment the token arrives, without this screen being
  // drawn at all.
  //
  // What follows is what is left when the engine refused that navigation. A
  // control rather than a sentence: there is nothing to explain, only
  // somewhere to go, and the operator was explicit that a screen reporting its
  // own limits is not a screen worth drawing.
  const standingOpen = body.querySelector('[data-preview-open]') as HTMLAnchorElement | null;
  const out = standingOpen ?? el('a', { className: 'btn btn--accent preview-open' }, 'Open');
  if (!standingOpen) {
    body.replaceChildren();
    out.setAttribute('data-preview-open', '');
    // **No `target`.** This has to do by hand exactly what the automatic path
    // does — send *this* view to the document. A second context is the design
    // the operator rejected: the app is launched from the home screen, so the
    // view that appears has no chrome and no way back to it. An ordinary
    // same-view link keeps the app in history, which is what the way back
    // lands on.
    out.setAttribute('aria-label', `Open ${leaf(view.path)}`);
    body.appendChild(out);
  }
  const href = `/preview/${token}`;
  if (out.getAttribute('href') !== href) out.setAttribute('href', href);
}

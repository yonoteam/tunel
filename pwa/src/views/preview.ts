import type { Origin } from '../model/types.js';
import { originLabel } from '../model/file-view.js';
import { backLabel, el, LOADING } from './parts.js';
import { clearPdfFrame, syncPdfFrame } from './pdf-frame.js';

/** The token is a bearer capability for one file within the server's validity
 *  window. Build the document URL only from it, never from a path or session id.
 *  The server verifies `kind`; a filename alone cannot establish that a file
 *  is a PDF. Kind and token remain absent while the request is pending.
 *
 *  The listing supplies `total` before downloading so size refusals can
 *  be decided locally. Distinguish `refused`, a local decision not to request the
 *  preview or a correlated server refusal, from `unanswered`, a request
 *  that produced no specific answer or a viewer that could not draw it. */
export interface PreviewView {
  readonly modelId: string;
  readonly path: string;
  readonly from: Origin;
  readonly checking?: true;
  readonly total?: number;
  readonly kind?: string;
  readonly token?: string;
  readonly refused?: string;
  readonly unanswered?: boolean;
}

export interface PreviewHandlers {
  /** Return to where the file was opened. */
  onFileBack(): void;
  /** The in-app viewer could not fetch or draw the document behind `token`. */
  onPdfFailed(token: string): void;
}

/** The opening message shows an explicit pending state so a slow request does not resemble a failed
 *  preview with only a back control. */

/** A lost reply, viewer failure or unavailable server uses the same retry sentence. */
export const NOTHING_CAME_BACK = 'Couldn’t open. Try again.';

/** Share the cause-to-sentence map with the PDF opened through a `.tex` file. */
export function refusalSentence(word: string): string {
  switch (word) {
    case 'too_large': return 'This file is too large to show.';
    case 'not_previewable':
    case 'not_a_file': return 'This file could not be shown as a document.';
    case 'not_found': return 'Nothing is there any more.';
    default: return NOTHING_CAME_BACK;
  }
}

function leaf(path: string): string {
  return path.slice(path.lastIndexOf('/') + 1);
}

/** Character budget estimated for 14px monospace on a 390px screen, allowing
 *  for `~`, gutters and size. Layout is not yet available here, so CSS ellipsis
 *  covers paths that still overflow. */
const PATH_LINE_CHARS = 34;

/** Elide the middle to preserve both directory context and the filename.
 *  Cut only at separators to avoid displaying partial directory names as
 *  real names. Keep an over-budget filename intact even if no head fits. */
export function previewPath(path: string): string {
  if (path.length <= PATH_LINE_CHARS) return path;
  const parts = path.split('/');
  const name = parts[parts.length - 1] ?? path;
  let head = '';
  for (const part of parts.slice(0, -1)) {
    const grown = head === '' ? part : `${head}/${part}`;
    if (grown.length + 3 + name.length > PATH_LINE_CHARS) break;
    head = grown;
  }
  return head === '' ? `…/${name}` : `${head}/…/${name}`;
}

/** Refusal or an unanswered request invalidates any retained token. Only PDF
 *  tokens identify a document the server serves. */
function opening(view: PreviewView): string | null {
  if (view.refused !== undefined || view.unanswered === true) return null;
  if (view.kind !== 'pdf') return null;
  return view.token !== undefined && view.token !== '' ? view.token : null;
}

/** The preview renderer reuses controls across redraws so events cannot replace a target mid-tap. */
export function renderPreview(root: HTMLElement, view: PreviewView, h: PreviewHandlers): void {
  // Compare resident and path separately. Arbitrary path characters could
  // collide with a delimiter in a joined key. Reuse the shell for the same pair.
  let shell = root.firstElementChild as HTMLElement | null;
  const fresh = !shell
    || shell.getAttribute('data-preview-shell') === null
    || shell.getAttribute('data-preview-model') !== view.modelId
    || shell.getAttribute('data-preview-file') !== view.path;

  if (fresh) {
    root.replaceChildren();
    shell = el('div', { className: 'files-column' });
    shell.setAttribute('data-preview-shell', '');
    shell.setAttribute('data-preview-model', view.modelId);
    shell.setAttribute('data-preview-file', view.path);

    const nav = el('div', { className: 'filesnav' });
    const back = el('button', { className: 'back-btn' });
    back.setAttribute('data-preview-back', '');
    nav.appendChild(back);
    const title = el('div', { className: 'filestitle' });
    title.setAttribute('data-preview-title', '');
    nav.appendChild(title);
    shell.appendChild(nav);

    // Display the selected path as text, without another editable field,
    // spelled as the explorer's path field spells it: `~/` then the path.
    const field = el('div', { className: 'field pathfield is-static' });
    field.setAttribute('data-preview-path', '');
    const glyph = el('span', { className: 'pathglyph' }, '~/');
    glyph.setAttribute('aria-hidden', 'true');
    field.appendChild(glyph);
    const line = el('span', { className: 'pathtext' });
    line.setAttribute('data-preview-pathtext', '');
    field.appendChild(line);
    shell.appendChild(field);

    shell.appendChild(el('div', { className: 'preview-body' }));
    root.appendChild(shell);
  }

  const s = shell!;
  (s.querySelector('[data-preview-title]') as HTMLElement).textContent = leaf(view.path);
  (s.querySelector('[data-preview-pathtext]') as HTMLElement).textContent = previewPath(view.path);
  const back = s.querySelector('[data-preview-back]') as HTMLElement;
  back.replaceChildren(backLabel(originLabel(view.from)));
  back.onclick = () => h.onFileBack();

  const token = opening(view);
  const body = s.querySelector('.preview-body') as HTMLElement;
  if (token === null) {
    // Expose state separately so tests need not depend on the displayed sentence.
    const state = view.refused !== undefined ? 'refused'
      : view.unanswered === true ? 'unanswered'
        : 'opening';
    const sentence = view.refused !== undefined ? refusalSentence(view.refused)
      : view.unanswered === true ? NOTHING_CAME_BACK
        : LOADING;
    const standing = body.querySelector('[data-preview-status]') as HTMLElement | null;
    // Preserve unchanged live regions to avoid repeated announcements.
    if (standing && standing.getAttribute('data-preview-state') === state) return;
    // Take the frame away when the answer becomes invalid so no stale
    // document remains beneath the failure sentence.
    clearPdfFrame(body);
    body.replaceChildren();
    const said = el('div', { className: 'preview-status' }, sentence);
    said.setAttribute('data-preview-status', '');
    said.setAttribute('data-preview-state', state);
    said.setAttribute('role', 'status');
    body.appendChild(said);
    return;
  }

  // The PDF is drawn by pdf.js in a sandboxed frame. A PDF framed as itself
  // showed only its first page on the operator's phone, and handing it to
  // the phone's own viewer left the app with no way back drawn on screen.
  syncPdfFrame(body, token, (t) => h.onPdfFailed(t));
}

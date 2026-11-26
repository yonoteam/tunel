/** The file screen: every text file opens in the editor. Markdown has a
 *  rendered view behind the App switch, and HTML's rendered view is the app
 *  view, which draws this module's editor body as its source.
 *
 *  Leaving the file is the only save. The screen never writes: its controls
 *  report to the shell, which reads the editor once and hands the model a
 *  report (`EditedReport`). The editor itself lives in a host element that
 *  survives redraws, so the cursor, the selection, Undo's history and the
 *  open keyboard are never rebuilt. */

import { backLabel, dismissible, el, wordSwitch } from './parts.js';
import { renderMarkdown, upgradeMarkdownPaths } from './markdown.js';
import { EDGE_REFUSAL_SENTENCE } from './files.js';
import { readRefusalSentence } from '../model/refusals.js';
import type { EditorDoc } from '../model/types.js';
import { hasRenderedView, texPdfSibling } from '../model/editor-doc.js';
import { clearPdfFrame, syncPdfFrame } from './pdf-frame.js';
import { NOTHING_CAME_BACK } from './preview.js';
import { editorTakesText, type DictationTarget } from '../dictation.js';
// Types only: the editor module is loaded at run time (`/editor.js`).
import type { EditorHandle, EditorLang } from '../editor/editor.js';

const SVG_NS = 'http://www.w3.org/2000/svg';

/** What the shell loads from `/editor.js`, once. */
export interface EditorModule {
  mountEditor(
    parent: HTMLElement,
    opts: { text: string; lang: EditorLang; onDirty(dirty: boolean): void },
  ): EditorHandle;
  langFor(path: string): EditorLang;
}

export interface EditorScreenView {
  readonly modelId: string;
  readonly path: string;
  /** The resident's name, for the conflict sheet. */
  readonly resident: string;
  /** Back's label: where Back goes. */
  readonly back: string;
  readonly doc: EditorDoc;
  /** The App switch is on: the rendered view is shown, not the editor. */
  readonly rendered: boolean;
  /** The file type has a rendered view, so the bar carries the switch. */
  readonly switchable: boolean;
  /** Null until the editor bundle has loaded. */
  readonly module: EditorModule | null;
  /** Markdown link candidates, as written in the file, to the files they
   *  name. */
  readonly links?: ReadonlyMap<string, string>;
}

export interface EditorScreenHandlers {
  onEditorBack(): void;
  /** The App switch was turned on (rendered view) or off (editor). */
  onEditorSwitch(on: boolean): void;
  /** The editor's throttled dirty notice, for showing Undo only. */
  onEditorDirty(dirty: boolean): void;
  /** A path typed into the path field. */
  onEditorPath(path: string): void;
  /** A link in the rendered view, to a file relative to the resident's root. */
  onEditorLink(path: string): void;
  onEditorRetry(): void;
  onEditorConflict(choice: 'mine' | 'disk' | 'compare'): void;
  /** The in-app viewer could not fetch or draw the PDF behind `token`.
   *  Only a `.tex` file's rendered view draws one, which an app's source
   *  never shows. */
  onPdfFailed?(token: string): void;
  /** A tap on the editor's microphone (see `Handlers.onDictationTap`). */
  onDictationTap?(modelId: string, target: DictationTarget, event: PointerEvent): void;
}

export const FAILED_SAVE_LINE = 'This file was not saved. Your changes are kept.';
/** An existing sentence: the read that got no answer. Tapping it asks again. */
const NO_ANSWER = 'Nothing came back from that read. Ask for it again.';
const LOADING = 'Loading…';

export { hasRenderedView };

function leaf(path: string): string {
  return path.slice(path.lastIndexOf('/') + 1);
}

function folderOf(path: string): string {
  const cut = path.lastIndexOf('/');
  return cut === -1 ? '' : path.slice(0, cut);
}

/** The spellings a Markdown link candidate is asked as: relative to the
 *  file's folder first, then as the chat resolves it. */
export function linkSpellings(filePath: string, candidate: string): string[] {
  const folder = folderOf(filePath);
  if (folder === '' || candidate.startsWith('/')) return [candidate];
  return [`${folder}/${candidate}`, candidate];
}

/** Candidates as written to the files they name. The folder-relative
 *  answer wins. */
export function linkTargets(
  filePath: string, candidates: readonly string[], resolved: Readonly<Record<string, string>> | undefined,
): Map<string, string> {
  const out = new Map<string, string>();
  if (!resolved) return out;
  for (const c of candidates) {
    for (const spelling of linkSpellings(filePath, c)) {
      const found = resolved[spelling];
      if (found !== undefined) { out.set(c, found); break; }
    }
  }
  return out;
}

/* The mounted editor, keyed by its host element, so a redraw finds it and
 * the shell can read it at the moment of a leave. */
interface Mounted {
  readonly modelId: string;
  readonly path: string;
  readonly handle: EditorHandle;
  /** The document's `load` the editor was made for. */
  readonly load: number | undefined;
  /** Characters of `doc.loaded` handed to the editor so far. */
  fed: number;
  finished: boolean;
  readOnly: boolean;
  h: EditorScreenHandlers;
}
const mounted = new WeakMap<HTMLElement, Mounted>();

function mountedIn(root: ParentNode): { host: HTMLElement; m: Mounted } | null {
  const host = root.querySelector('[data-editor-host]') as HTMLElement | null;
  const m = host ? mounted.get(host) : undefined;
  return host && m ? { host, m } : null;
}

/** The editor shown under `root` for this file, holding the whole text the
 *  model has loaded. Null while it is not mounted. */
export function editorIn(root: ParentNode, modelId: string, path: string): EditorHandle | null {
  const found = mountedIn(root);
  if (!found || found.m.modelId !== modelId || found.m.path !== path) return null;
  return found.m.handle;
}

/** Whether every loaded character has reached the editor. */
export function editorCaughtUp(root: ParentNode, doc: EditorDoc): boolean {
  const found = mountedIn(root);
  return found !== null && found.m.modelId === doc.modelId && found.m.path === doc.path
    && found.m.fed === doc.loaded.length && (!doc.complete || found.m.finished);
}

/** A save that stayed on the file landed, and `doc.loaded` is now the saved
 *  text, which the editor already holds. It becomes the editor's baseline,
 *  and the loaded text is not fed to it again. */
export function editorSaved(root: ParentNode, doc: EditorDoc): void {
  const found = mountedIn(root);
  if (!found || found.m.modelId !== doc.modelId || found.m.path !== doc.path) return;
  found.m.fed = doc.loaded.length;
  found.m.handle.markSaved();
}

function destroyMounted(host: HTMLElement | null): void {
  if (!host) return;
  mounted.get(host)?.handle.destroy();
  mounted.delete(host);
}

/** Destroy the editor under `root`, if any, before its screen is replaced. */
export function clearEditor(root: ParentNode): void {
  for (const host of root.querySelectorAll('[data-editor-host]')) destroyMounted(host as HTMLElement);
}

function icon(paths: readonly string[]): SVGSVGElement {
  const svg = document.createElementNS(SVG_NS, 'svg');
  svg.setAttribute('class', 'i');
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('aria-hidden', 'true');
  for (const d of paths) {
    const p = document.createElementNS(SVG_NS, 'path');
    p.setAttribute('d', d);
    svg.appendChild(p);
  }
  return svg;
}

/** The curved arrow that takes back the last change. */
export function undoButton(): HTMLButtonElement {
  const b = el('button', { className: 'undo-btn' }) as HTMLButtonElement;
  b.type = 'button';
  b.setAttribute('data-file-undo', '');
  b.setAttribute('aria-label', 'Undo');
  b.title = 'Undo';
  b.appendChild(icon(['M9 14L4 9l5-5', 'M4 9h10.5a5.5 5.5 0 010 11H11']));
  return b;
}

const switchLabels = new WeakMap<HTMLElement, HTMLLabelElement>();

/** The bar's right end: the App switch, or Undo while there are changes.
 *  The rendered view always shows the switch, because it is the way back
 *  to the editor. */
export function syncRightSlot(
  slot: HTMLElement, sw: HTMLInputElement | null, opts: {
    readonly switchable: boolean; readonly on: boolean; readonly dirty: boolean;
    onSwitch(on: boolean): void; onUndo(): void;
  },
): void {
  // The control not shown is taken out of the bar, not hidden: a hidden
  // control is still a control to the target checks and to assistive
  // technology.
  const showUndo = opts.dirty && !opts.on;
  let undo = slot.querySelector('[data-file-undo]') as HTMLButtonElement | null;
  if (showUndo && !undo) {
    undo = undoButton();
    slot.appendChild(undo);
  } else if (!showUndo && undo) {
    undo.remove();
    undo = null;
  }
  if (undo) undo.onclick = () => opts.onUndo();
  // Once taken out, the switch is found through its slot.
  const label = switchLabels.get(slot) ?? (sw?.closest('label') as HTMLLabelElement | null) ?? null;
  if (!label) return;
  switchLabels.set(slot, label);
  const input = label.querySelector('input') as HTMLInputElement;
  const showSwitch = opts.switchable && !showUndo;
  if (showSwitch && !label.isConnected) slot.prepend(label);
  else if (!showSwitch && label.isConnected) label.remove();
  // The checked state follows the screen, never the tap: restore it and
  // let navigation decide.
  if (input.checked !== opts.on) input.checked = opts.on;
  input.onchange = () => {
    const asked = input.checked;
    input.checked = opts.on;
    opts.onSwitch(asked);
  };
}

/* The handlers of the latest draw, per column, for the microphone's
 * listeners, which are bound once. */
const barHandlers = new WeakMap<HTMLElement, EditorScreenHandlers>();

/** The microphone and its status line. The words go to the editor's cursor
 *  without focusing it, so an open keyboard stays open and a closed one
 *  stays closed. */
function dictateButton(column: HTMLElement): { button: HTMLButtonElement; status: HTMLElement } {
  const b = el('button', { className: 'dictate-button' }) as HTMLButtonElement;
  b.type = 'button';
  b.setAttribute('data-dictate', '');
  b.setAttribute('aria-label', 'Dictate');
  b.title = 'Dictate';
  // Inline, as in the composer, so a cached stylesheet cannot shrink it.
  b.style.width = '52px';
  b.style.height = '52px';
  b.appendChild(icon(['M12 3a3 3 0 0 0-3 3v6a3 3 0 0 0 6 0V6a3 3 0 0 0-3-3zm-7 9a7 7 0 0 0 14 0M12 19v3M8 22h8']));
  b.disabled = true;
  const status = el('div', { className: 'dictation-status' });
  status.setAttribute('data-dictation-status', '');
  status.setAttribute('role', 'status');
  status.setAttribute('aria-live', 'polite');
  status.setAttribute('aria-atomic', 'true');
  // Cancelling pointerdown keeps the focus, and so the keyboard and the
  // cursor, in the editor. WebKit then drops the click, so the tap acts
  // on pointerup.
  b.addEventListener('pointerdown', (event) => event.preventDefault());
  b.addEventListener('pointerup', (event) => {
    const h = barHandlers.get(column);
    const found = mountedIn(column);
    if (!h?.onDictationTap || !found) return;
    h.onDictationTap(found.m.modelId, {
      kind: 'editor', shell: found.host, editor: found.m.handle, button: b, status,
    }, event);
  });
  return { button: b, status };
}

/** The microphone takes a tap while the editor on screen takes text, and
 *  always while it is recording, so the tap that stops it is never lost. */
function syncDictate(column: HTMLElement, bar: HTMLElement, h: EditorScreenHandlers): void {
  barHandlers.set(column, h);
  const b = bar.querySelector('[data-dictate]') as HTMLButtonElement;
  const live = b.hasAttribute('data-recording') || b.hasAttribute('data-dictation-busy');
  const found = mountedIn(column);
  b.disabled = !live && (h.onDictationTap === undefined || found === null || !editorTakesText(found.host));
}

/** One row of the comparison. */
export interface DiffRow {
  readonly kind: 'head' | 'del' | 'add';
  readonly text: string;
}

/** The longest-common-subsequence table is quadratic, so a middle section
 *  larger than this is shown as removed and added whole. */
const DIFF_CELLS_MAX = 1_000_000;

/** The lines that differ between the version on disk and the operator's,
 *  in runs, each run headed by its line number on disk. */
export function lineDiff(disk: string, mine: string): DiffRow[] {
  const a = disk.split(/\r\n|\n/);
  const b = mine.split(/\r\n|\n/);
  let pre = 0;
  while (pre < a.length && pre < b.length && a[pre] === b[pre]) pre++;
  let post = 0;
  while (post < a.length - pre && post < b.length - pre
    && a[a.length - 1 - post] === b[b.length - 1 - post]) post++;
  const A = a.slice(pre, a.length - post);
  const B = b.slice(pre, b.length - post);
  type Op = { readonly k: 'eq' | 'del' | 'add'; readonly t: string; readonly line: number };
  const ops: Op[] = [];
  if (A.length * B.length <= DIFF_CELLS_MAX) {
    const n = A.length;
    const m = B.length;
    const w = m + 1;
    const lcs = new Uint32Array((n + 1) * w);
    for (let i = n - 1; i >= 0; i--) {
      for (let j = m - 1; j >= 0; j--) {
        lcs[i * w + j] = A[i] === B[j] ? lcs[(i + 1) * w + j + 1]! + 1
          : Math.max(lcs[(i + 1) * w + j]!, lcs[i * w + j + 1]!);
      }
    }
    let i = 0;
    let j = 0;
    while (i < n || j < m) {
      if (i < n && j < m && A[i] === B[j]) { ops.push({ k: 'eq', t: A[i]!, line: pre + i + 1 }); i++; j++; }
      // Within a run, the lines on disk come first, then the operator's.
      else if (i < n && (j >= m || lcs[(i + 1) * w + j]! >= lcs[i * w + j + 1]!)) {
        ops.push({ k: 'del', t: A[i]!, line: pre + i + 1 }); i++;
      } else { ops.push({ k: 'add', t: B[j]!, line: pre + i + 1 }); j++; }
    }
  } else {
    A.forEach((t, i) => ops.push({ k: 'del', t, line: pre + i + 1 }));
    B.forEach((t) => ops.push({ k: 'add', t, line: pre + A.length + 1 }));
  }
  const rows: DiffRow[] = [];
  let inRun = false;
  for (const op of ops) {
    if (op.k === 'eq') { inRun = false; continue; }
    if (!inRun) { rows.push({ kind: 'head', text: `Line ${op.line}` }); inRun = true; }
    rows.push({ kind: op.k, text: `${op.k === 'del' ? '−' : '+'} ${op.t}` });
  }
  return rows;
}

function sheetSignature(view: EditorScreenView): string {
  const c = view.doc.conflict;
  if (!c) return '';
  return JSON.stringify([
    view.doc.modelId, view.doc.path, c.diskSha256, c.save.uploadId, c.diskText !== undefined,
    c.comparing !== undefined, c.compareRefused ?? null, c.diskTooLarge === true, c.diskUnknown === true,
  ]);
}

function drawSheet(slot: HTMLElement, view: EditorScreenView, h: EditorScreenHandlers): void {
  const sig = sheetSignature(view);
  if (slot.getAttribute('data-drawn') === sig) return;
  slot.setAttribute('data-drawn', sig);
  slot.replaceChildren();
  const c = view.doc.conflict;
  if (!c) return;
  const wrap = el('div', { className: 'sheetwrap' });
  const sheet = el('div', { className: 'sheet' });
  sheet.setAttribute('role', 'dialog');
  sheet.setAttribute('aria-modal', 'true');
  wrap.appendChild(sheet);
  const button = (text: string, attr: string, choice: 'mine' | 'disk' | 'compare', accent = false) => {
    const b = el('button', { className: `btn btn--wide${accent ? ' btn--accent' : ''}` }, text) as HTMLButtonElement;
    b.type = 'button';
    b.setAttribute(attr, '');
    b.onclick = () => h.onEditorConflict(choice);
    return b;
  };
  // A file grown past the editor's ceiling, or an answer with no hash,
  // cannot be saved over: the model refuses "mine" there.
  const canKeepMine = c.diskTooLarge !== true && c.diskUnknown !== true;
  if (c.diskText !== undefined) {
    sheet.setAttribute('data-file-compare', '');
    sheet.appendChild(el('h3', {}, 'Your version and the version on disk'));
    const diff = el('div', { className: 'diff' });
    diff.setAttribute('data-file-diff', '');
    for (const row of lineDiff(c.diskText, c.save.text)) {
      const line = el('div', { className: row.kind }, row.text);
      line.setAttribute('data-diff', row.kind);
      diff.appendChild(line);
    }
    sheet.appendChild(diff);
    sheet.appendChild(el('p', {}, 'Red is on disk. Green is yours.'));
  } else {
    sheet.setAttribute('data-file-conflict', '');
    sheet.appendChild(el('h3', {}, 'This file changed while you were editing'));
    sheet.appendChild(el('p', {},
      `${view.resident} saved a new version of ${leaf(view.path)} after you opened it. Nothing is lost yet.`));
    if (c.compareRefused !== undefined) {
      const line = el('p', { className: 'hint is-halt' }, readRefusalSentence(c.compareRefused));
      line.setAttribute('data-file-compare-refused', c.compareRefused);
      line.setAttribute('role', 'status');
      sheet.appendChild(line);
    }
    if (c.diskTooLarge !== true) {
      const compare = button('Compare the two versions', 'data-file-compare-btn', 'compare');
      if (c.comparing) {
        compare.disabled = true;
        compare.setAttribute('aria-busy', 'true');
      }
      sheet.appendChild(compare);
    }
  }
  if (canKeepMine) sheet.appendChild(button('Save my version', 'data-file-mine', 'mine', true));
  sheet.appendChild(button('Use the version on disk', 'data-file-disk', 'disk'));
  slot.appendChild(wrap);
}

/** Lines above the text: a failed save, a file that stopped loading, a
 *  window that got no answer. Each is drawn once per appearance. */
let failedAppearances = 0;

function drawLines(slot: HTMLElement, view: EditorScreenView, h: EditorScreenHandlers): void {
  const d = view.doc;
  const showEditor = !view.rendered;
  const want: string[] = [];
  if (showEditor && d.failed) want.push('failed');
  if (showEditor && d.stuck !== undefined) want.push(`stuck:${d.stuck}`);
  if (d.unanswered) want.push('unanswered');
  if (d.failed !== true) slot.removeAttribute('data-failed-appearance');
  let appearance = slot.getAttribute('data-failed-appearance');
  if (d.failed === true && appearance === null) {
    appearance = String(++failedAppearances);
    slot.setAttribute('data-failed-appearance', appearance);
  }
  const sig = want.join('|');
  if (slot.getAttribute('data-drawn') === sig) return;
  slot.setAttribute('data-drawn', sig);
  slot.replaceChildren();
  for (const w of want) {
    if (w === 'failed') {
      const line = el('div', { className: 'hint is-halt file-line' });
      line.setAttribute('data-file-failed', '');
      line.setAttribute('role', 'status');
      const words = el('span', {}, FAILED_SAVE_LINE);
      words.style.flex = '1';
      line.appendChild(words);
      const shown = dismissible(line, `file-failed:${d.modelId}:${d.path}:${appearance}`);
      if (shown) slot.appendChild(shown);
    } else if (w.startsWith('stuck:')) {
      const line = el('div', { className: 'banner is-halt' }, EDGE_REFUSAL_SENTENCE);
      line.setAttribute('data-reader-refused', d.stuck!);
      line.setAttribute('role', 'status');
      slot.appendChild(line);
    } else {
      const retry = el('button', { className: 'hint is-halt file-retry' }, NO_ANSWER) as HTMLButtonElement;
      retry.type = 'button';
      retry.setAttribute('data-file-retry', '');
      retry.onclick = () => h.onEditorRetry();
      slot.appendChild(retry);
    }
  }
}

function waiting(): HTMLElement {
  const w = el('div', { className: 'reader-wait' }, LOADING);
  w.setAttribute('data-file-loading', '');
  w.setAttribute('role', 'status');
  return w;
}

function drawEditor(body: HTMLElement, view: EditorScreenView, h: EditorScreenHandlers): void {
  const d = view.doc;
  let host = body.querySelector(':scope > [data-editor-host]') as HTMLElement | null;
  let m = host ? mounted.get(host) : undefined;
  // A different file, or the same file read again from the start (the
  // version on disk was chosen), needs a fresh editor. A new `load` says
  // so even when the earlier text was empty. Shorter text says so for a
  // document made without one.
  if (host && (!m || m.modelId !== d.modelId || m.path !== d.path || m.load !== d.load
    || d.loaded.length < m.fed)) {
    destroyMounted(host);
    host.remove();
    host = null;
    m = undefined;
  }
  const firstWindowIn = d.bytes > 0 || d.complete;
  if (!host) {
    if (!firstWindowIn || view.module === null) {
      if (!body.querySelector(':scope > [data-file-loading]')) body.replaceChildren(waiting());
      return;
    }
    body.replaceChildren();
    host = el('div', { className: 'editor-host' });
    host.setAttribute('data-editor-host', '');
    body.appendChild(host);
    const record: Mounted = {
      modelId: d.modelId, path: d.path, load: d.load, fed: d.loaded.length, finished: false, readOnly: false, h,
      handle: view.module.mountEditor(host, {
        text: d.loaded, lang: view.module.langFor(d.path),
        onDirty: (dirty) => record.h.onEditorDirty(dirty),
      }),
    };
    mounted.set(host, record);
    m = record;
  }
  const rec = m!;
  rec.h = h;
  if (d.loaded.length > rec.fed) {
    rec.handle.append(d.loaded.slice(rec.fed));
    rec.fed = d.loaded.length;
  }
  if (d.complete && !rec.finished) {
    rec.handle.finishLoading();
    rec.finished = true;
  }
  // Read-only while a save is in flight, while the conflict sheet is open,
  // and for good once the file stopped loading.
  const readOnly = d.saving !== undefined || d.conflict !== undefined || d.stuck !== undefined;
  if (readOnly !== rec.readOnly) {
    rec.handle.setReadOnly(readOnly);
    rec.readOnly = readOnly;
  }
}

/** A `.tex` file's rendered view: its PDF in the in-app viewer. It does not
 *  wait for the file's own text, only for the PDF's token. */
function drawPdf(body: HTMLElement, view: EditorScreenView, h: EditorScreenHandlers): void {
  const ask = view.doc.pdf;
  if (ask?.token !== undefined) {
    syncPdfFrame(body, ask.token, (t) => h.onPdfFailed?.(t));
    return;
  }
  clearPdfFrame(body);
  if (ask?.unanswered) {
    if (body.querySelector(':scope > [data-file-pdf-unanswered]')) return;
    const said = el('div', { className: 'preview-status' }, NOTHING_CAME_BACK);
    said.setAttribute('data-file-pdf-unanswered', '');
    said.setAttribute('role', 'status');
    body.replaceChildren(said);
    return;
  }
  if (!body.querySelector(':scope > [data-file-loading]')) body.replaceChildren(waiting());
}

function drawRendered(body: HTMLElement, view: EditorScreenView, h: EditorScreenHandlers): void {
  const d = view.doc;
  if (texPdfSibling(d.path) !== null) { drawPdf(body, view, h); return; }
  if (!d.complete) {
    if (!body.querySelector(':scope > [data-file-loading]')) body.replaceChildren(waiting());
    return;
  }
  const links = view.links ?? new Map<string, string>();
  let md = body.querySelector(':scope > .md') as HTMLElement | null;
  const textKey = `${d.modelId}\u0000${d.path}\u0000${d.loaded.length}\u0000${d.baseSha256 ?? ''}`;
  if (!md || md.getAttribute('data-file-text') !== textKey || mdText.get(md) !== d.loaded) {
    md = renderMarkdown(d.loaded, { onPath: (p) => h.onEditorLink(p), resolved: links });
    md.setAttribute('data-file-text', textKey);
    md.setAttribute('data-file-rendered', '');
    mdText.set(md, d.loaded);
    body.replaceChildren(md);
    return;
  }
  // The text is unchanged: turn newly resolved links into buttons in place,
  // so the reading position stays.
  upgradeMarkdownPaths(md, links, (p) => h.onEditorLink(p));
}
const mdText = new WeakMap<HTMLElement, string>();

/** Everything below the bar: the lines, the body, the bottom bar and the
 *  sheet. Drawn into `column`, after whatever the caller put first. */
export function renderEditorBody(column: HTMLElement, view: EditorScreenView, h: EditorScreenHandlers): void {
  let lines = column.querySelector(':scope > [data-file-lines]') as HTMLElement | null;
  if (!lines) {
    lines = el('div', { className: 'hint-slot' });
    lines.setAttribute('data-file-lines', '');
    const body = el('div', { className: 'file-body' });
    body.setAttribute('data-file-body', '');
    const bar = el('div', { className: 'edit-bar' });
    bar.setAttribute('data-edit-bar', '');
    const dictate = dictateButton(column);
    bar.append(dictate.button, dictate.status);
    const sheet = el('div');
    sheet.setAttribute('data-file-sheet', '');
    column.append(lines, body, bar, sheet);
  }
  const body = column.querySelector(':scope > [data-file-body]') as HTMLElement;
  const bar = column.querySelector(':scope > [data-edit-bar]') as HTMLElement;
  const sheet = column.querySelector(':scope > [data-file-sheet]') as HTMLElement;
  drawLines(lines, view, h);
  const mode = view.rendered ? 'rendered' : 'editor';
  if (body.getAttribute('data-file-view') !== mode) {
    destroyMounted(body.querySelector(':scope > [data-editor-host]') as HTMLElement | null);
    clearPdfFrame(body);
    body.replaceChildren();
    body.setAttribute('data-file-view', mode);
  }
  if (view.rendered) drawRendered(body, view, h);
  else drawEditor(body, view, h);
  // The rendered views have no bar.
  bar.hidden = view.rendered;
  syncDictate(column, bar, h);
  drawSheet(sheet, view, h);
}

/** The file screen. Reuses its shell across redraws, and rebuilds it for
 *  another file. */
export function renderEditorScreen(root: HTMLElement, view: EditorScreenView, h: EditorScreenHandlers): void {
  let shell = root.firstElementChild as HTMLElement | null;
  const fresh = !shell
    || shell.getAttribute('data-editor-screen') === null
    || shell.getAttribute('data-editor-model') !== view.modelId
    || shell.getAttribute('data-editor-path') !== view.path;
  if (fresh) {
    clearEditor(root);
    root.replaceChildren();
    shell = el('div', { className: 'files-column' });
    shell.setAttribute('data-editor-screen', '');
    shell.setAttribute('data-editor-model', view.modelId);
    shell.setAttribute('data-editor-path', view.path);

    const nav = el('div', { className: 'filesnav' });
    const back = el('button', { className: 'back-btn' });
    back.setAttribute('type', 'button');
    back.setAttribute('data-file-back', '');
    nav.appendChild(back);
    const title = el('div', { className: 'filestitle' }, leaf(view.path));
    title.setAttribute('data-file-title', '');
    nav.appendChild(title);
    const slot = el('div', { className: 'source-slot' });
    slot.setAttribute('data-file-right', '');
    slot.appendChild(wordSwitch('App', 'data-file-switch'));
    nav.appendChild(slot);
    shell.appendChild(nav);

    const field = el('div', { className: 'field pathfield' });
    const glyph = el('span', { className: 'pathglyph' });
    glyph.setAttribute('aria-hidden', 'true');
    field.appendChild(glyph);
    const input = el('input') as HTMLInputElement;
    input.setAttribute('data-file-path', '');
    input.setAttribute('aria-label', 'Path');
    input.setAttribute('autocapitalize', 'off');
    input.setAttribute('autocorrect', 'off');
    input.setAttribute('autocomplete', 'off');
    input.setAttribute('spellcheck', 'false');
    field.appendChild(input);
    shell.appendChild(field);
    root.appendChild(shell);
  }
  const s = shell!;
  const back = s.querySelector('[data-file-back]') as HTMLElement;
  if (back.getAttribute('data-label') !== view.back) {
    back.replaceChildren(backLabel(view.back));
    back.setAttribute('data-label', view.back);
  }
  back.onclick = () => h.onEditorBack();

  const slot = s.querySelector('[data-file-right]') as HTMLElement;
  syncRightSlot(slot, s.querySelector('[data-file-switch]') as HTMLInputElement, {
    switchable: view.switchable, on: view.rendered, dirty: view.doc.dirty === true,
    onSwitch: (on) => h.onEditorSwitch(on),
    onUndo: () => {
      // A recording holds fixed positions in the text. Undoing an earlier
      // edit under it would put its words in the wrong place, so Undo waits
      // for the recording to end.
      if (s.querySelector('[data-editor-host]')?.hasAttribute('data-dictation-state')) return;
      editorIn(s, view.modelId, view.path)?.undo();
    },
  });

  const input = s.querySelector('[data-file-path]') as HTMLInputElement;
  const glyph = input.previousElementSibling as HTMLElement;
  const refreshGlyph = () => {
    glyph.textContent = input.value.startsWith('/') ? '' : input.value === '' ? '~' : '~/';
  };
  if (document.activeElement !== input && input.value !== view.path && !input.hasAttribute('data-typed')) {
    input.value = view.path;
  }
  const restore = () => {
    input.value = view.path;
    input.removeAttribute('data-typed');
    refreshGlyph();
  };
  input.oninput = () => { input.setAttribute('data-typed', ''); refreshGlyph(); };
  input.onkeydown = (ev: KeyboardEvent) => {
    if (ev.key === 'Enter') {
      ev.preventDefault();
      const typed = input.value.trim();
      input.blur();
      h.onEditorPath(typed);
    } else if (ev.key === 'Escape') {
      ev.preventDefault();
      restore();
    }
  };
  input.onblur = () => { restore(); };
  refreshGlyph();

  renderEditorBody(s, view, h);
}

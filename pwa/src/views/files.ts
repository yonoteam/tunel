import { backLabel, dismissible, el, relativeTime } from './parts.js';
import { documentFallback, pointerCapture } from './pointer.js';
import {
  nextRefill, nextRequest, spanLo,
  type LoadedWindow, type Span, type WindowHeight,
} from './reader-span.js';
import { RAIL_ABOVE_BYTES, WINDOW_TARGET_BYTES } from './reader-limits.js';
import type { FileEntry } from '../frame-body.js';
import { readRefusalSentence } from '../model/refusals.js';

const SVG_NS = 'http://www.w3.org/2000/svg';

/** The icon helper uses the SVG namespace. The HTML `el` helper cannot create rendering SVG nodes,
 *  and the corresponding helper in `browse.ts` is private. */
function icon(paths: string[], className = 'i'): SVGElement {
  const svg = document.createElementNS(SVG_NS, 'svg');
  svg.setAttribute('class', className);
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('aria-hidden', 'true');
  for (const d of paths) {
    const p = document.createElementNS(SVG_NS, 'path');
    p.setAttribute('d', d);
    svg.appendChild(p);
  }
  return svg;
}

const chevronIcon = () => icon(['M9 5l7 7-7 7'], 'i chev');
const folderIcon = () =>
  icon(['M3 7.5A1.5 1.5 0 014.5 6h4.2l2 2.4h8.8A1.5 1.5 0 0121 9.9V18a1.5 1.5 0 01-1.5 1.5h-15A1.5 1.5 0 013 18z'], 'i fold');
const fileIcon = () =>
  icon(['M6 3h8l5 5v13a0 0 0 010 0H6z', 'M14 3v5h5'], 'i fold is-file');
const upIcon = () => icon(['M12 19V6', 'M5 12l7-7 7 7'], 'i fold is-up');

/** Extend the model's `Span` so view and model use the same arithmetic and
 *  window shape, including wire names such as `first_line`. Keep rendering
 *  inputs readonly. Omit `modelId` because `FilesView` already supplies it.
 *
 *  Keep offsets per window: the last answer's offset does not locate the
 *  reader within a multi-window span. Rail placement uses the visible window,
 *  falling back to the span top where layout cannot be measured, and `total`.
 *  Missing `first_line` means the server's line-count bound was exceeded.
 *  Show percentage instead of inventing a 1-based line number.
 *
 *  A whole-file `refused` replaces text and accepts unknown reason strings for
 *  local wording. Edge refusals instead retain readable text and use
 *  `deadTop`/`deadBottom` with their reasons. Show `EDGE_REFUSAL_SENTENCE`
 *  beside that text, not in its place. */
export interface FileSpanView extends Readonly<Omit<Span, 'modelId'>> {
  /** A server reason for whole-file refusal, distinct from edge refusals. */
  readonly refused?: string;
  readonly loading?: boolean;
  /** The file was opened for editing and is larger than the editor takes. */
  readonly tooLargeToEdit?: true;
}

/** Above the text of a file the editor would not take for its size. */
export const TOO_LARGE_TO_EDIT_LINE = 'This file is too large to edit on the phone.';

/** The line drawn above a file too large to edit, or null. */
export function tooLargeLine(file: FileSpanView): HTMLElement | null {
  if (file.tooLargeToEdit !== true) return null;
  const line = el('div', { className: 'hint' }, TOO_LARGE_TO_EDIT_LINE);
  line.setAttribute('data-too-large-to-edit', '');
  line.setAttribute('role', 'status');
  return line;
}

/** Paths are relative to the resident's working directory. Empty means the
 *  root, not loading. Use `loading` to distinguish pending from empty listings.
 *  Showing `file` preserves listing state so returning does not refetch it.
 *
 *  Retain server ordering: folders before files, alphabetically within each.
 *  The server caps that order, so sorting locally would reorder only a subset. */
export interface FilesView {
  readonly modelId: string;
  readonly path: string;
  readonly entries: readonly FileEntry[];
  readonly file?: FileSpanView;
  /** The truncated field counts omitted listing entries. Omit the field rather than sending zero. */
  readonly truncated?: number;
  /** Display the server's read error. The app does not decide containment:
   *  `resolve_within` interprets all device-supplied paths. */
  readonly error?: string;
  readonly loading?: boolean;
  /** The reader's Back label: where the shown file was opened from.
   *  Absent means its folder, labelled Files. */
  readonly readerBack?: string;
}

/** The filesystem determines whether a read returns `file_listing` or
 *  `file_window`. Offset chooses a byte position, defaulting to zero for files,
 *  not the answer kind. Separate directory and file handlers express row intent
 *  but do not guarantee shape: the path may change between listing and tapping. */
export interface FilesHandlers {
  /** Send without an offset for a row listed as a directory. */
  onListDir(modelId: string, path: string): void;
  /** Every other file row opens the file in the editor. */
  onOpenFile(modelId: string, path: string): void;
  /** The reader's Back: where the file the reader shows was opened from. */
  onReaderBack(): void;
  /** Open PDFs in the browser's document viewer. Pages open as apps instead.
   *  Carry listing size for immediate display and local oversized-file refusal,
   *  since the preview wire has no size-specific refusal.
   *  Deliberate choice: file rows route automatically without a separate choice. */
  onPreview(modelId: string, path: string, total: number): void;
  /** Pass the tapped page or `tunel-app.toml` path. Pages open as static apps
   *  rooted at their folder, on a separate origin. */
  onOpenApp(modelId: string, path: string): void;
  /** Jump within the open file on rail release. Unlike a row read, this expects
   *  a window and discards the old span because distant ranges do not abut it. */
  onJumpTo(modelId: string, path: string, offset: number): void;
  /** Scrolling extends adjacent edges or refills evicted text inside the span.
   *  Retain and join the existing span, unlike `onJumpTo`. This keeps files
   *  readable without a rail. */
  onReadWindow(modelId: string, path: string, offset: number): void;
  /** Evict text only while scrolling is idle. Replacing text with spacers needs
   *  same-frame scroll correction, but writing `scrollTop` during iOS momentum
   *  scroll stops the gesture. Supply the nearby edge and measured heights to
   *  the state transition rather than mutating readonly view windows. */
  onReaderIdle(
    modelId: string, path: string, keepNear: 'top' | 'bottom',
    heights: readonly WindowHeight[],
  ): void;
  /** Send typed paths without guessing kind from spelling. A single request
   *  without offset returns either a listing or the file's first window.
   *  Probing as a directory first would cost another round trip and display a
   *  spurious refusal for ordinary file paths. */
  onOpenPath(modelId: string, path: string): void;
  onCloseFiles(): void;
}

/** The reader handler type allows other screens, including app Source, to reuse only the reader handlers. */
export type ReaderHandlers = Pick<FilesHandlers, 'onJumpTo' | 'onReadWindow' | 'onReaderIdle'>;

const SIZE_UNITS = ['B', 'KB', 'MB', 'GB', 'TB'];

/** Scale in powers of 1024. Use one decimal below 10 in scaled units, otherwise
 *  whole numbers. Byte values remain whole numbers. */
export function fileSize(bytes: number): string {
  let n = Math.max(0, bytes);
  let unit = 0;
  while (n >= 1024 && unit < SIZE_UNITS.length - 1) {
    n /= 1024;
    unit += 1;
  }
  const shown = unit === 0 || n >= 10 ? String(Math.round(n)) : n.toFixed(1);
  return `${shown} ${SIZE_UNITS[unit] ?? 'B'}`;
}

/** The server re-resolves joined paths against the session root, so local
 *  joining cannot bypass containment. */
function childPath(path: string, name: string): string {
  return path === '' ? name : `${path}/${name}`;
}

/** Remove one relative component without navigating above the session root.
 *  Rust remains authoritative for containment. */
function parentOf(path: string): string | null {
  if (path === '') return null;
  const cut = path.lastIndexOf('/');
  return cut === -1 ? '' : path.slice(0, cut);
}

/** Route by case-insensitive dotted suffix because listing supplies no bytes.
 *  This chooses a screen, not a verified file type: the server verifies PDFs,
 *  and `opensAsApp` takes precedence for pages. Names like `htmlish` stay text. */
const PREVIEWABLE = ['.html', '.htm', '.pdf'];

function previewable(name: string): boolean {
  const lower = name.toLowerCase();
  return PREVIEWABLE.some((ext) => lower.endsWith(ext));
}

/** The app check matches pages case-insensitively but the manifest exactly, as `tunel-cp` does.
 *  Reply path links use this rule too. PDFs use document preview instead. */
export function opensAsApp(name: string): boolean {
  const lower = name.toLowerCase();
  return lower.endsWith('.html') || lower.endsWith('.htm') || name === APP_MANIFEST;
}

/** The manifest name matches the one recognized by `tunel-cp`. */
export const APP_MANIFEST = 'tunel-app.toml';

/** The entry row reuses the session list and launch picker's stretched row-hit styling. */
function entryRow(view: FilesView, e: FileEntry, now: number, h: FilesHandlers): HTMLElement {
  // Keep unknown entry kinds visible as files rather than hiding their names.
  const isDir = e.kind === 'dir';
  const path = childPath(view.path, e.name);

  const row = el('div', { className: `dirrow ${isDir ? 'is-dir' : 'is-file'}` });
  row.setAttribute('data-entry', e.name);
  row.setAttribute('data-kind', isDir ? 'dir' : 'file');

  // A row tap opens the app view for pages and manifests, or previews PDFs.
  // Names select the route because contents are unavailable here.
  const asApp = !isDir && opensAsApp(e.name);
  const asDocument = !isDir && !asApp && previewable(e.name);

  const hit = el('button', { className: 'rowhit' });
  hit.setAttribute('aria-label', `${asDocument ? 'View' : 'Open'} ${e.name}`);
  // Every other file opens in the editor. Signed document requests return
  // a capability URL, not file bytes, so pass the listing size unavailable in
  // that answer.
  hit.onclick = () => (isDir ? h.onListDir(view.modelId, path)
    : asApp ? h.onOpenApp(view.modelId, path)
      : asDocument ? h.onPreview(view.modelId, path, e.size)
        : h.onOpenFile(view.modelId, path));
  row.appendChild(hit);

  row.appendChild(isDir ? folderIcon() : fileIcon());

  const main = el('div', { className: 'main' });
  main.appendChild(el('div', { className: 'name' }, e.name));

  const meta = el('div', { className: 'meta' });
  const parts: string[] = [];
  // Directory stat size does not measure its contents. Show file sizes only.
  if (!isDir) parts.push(fileSize(e.size));
  // Zero modification time represents failed stat, not an epoch date.
  if (e.modified > 0) parts.push(isDir ? `changed ${relativeTime(e.modified, now)}` : relativeTime(e.modified, now));
  parts.forEach((p, i) => {
    if (i > 0) meta.appendChild(el('span', { className: 'sep' }, '·'));
    meta.appendChild(el('span', {}, p));
  });
  main.appendChild(meta);
  row.appendChild(main);

  row.appendChild(chevronIcon());
  return row;
}

/** Omit upward navigation at the resident's working-directory root. */
function upRow(view: FilesView, parent: string, h: FilesHandlers): HTMLElement {
  const row = el('div', { className: 'dirrow is-up' });
  const hit = el('button', { className: 'rowhit' });
  hit.setAttribute('data-files-up', '');
  hit.setAttribute('aria-label', 'Up one folder');
  hit.onclick = () => h.onListDir(view.modelId, parent);
  row.appendChild(hit);
  row.appendChild(upIcon());
  const main = el('div', { className: 'main' });
  // Name the destination folder, using `~` for the session root.
  const label = parent === '' ? '~' : parent.slice(parent.lastIndexOf('/') + 1);
  main.appendChild(el('div', { className: 'name is-up' }, label));
  row.appendChild(main);
  return row;
}



/** Reads expose no nonce here. Number error appearances so a dismissal lasts
 *  through redraws but does not hide another failure after the error clears. */
let errorAttempts = 0;

/** Use one sentence for edge refusals, including binary text encountered after
 *  readable windows, because all reasons use the same next step. */
export const EDGE_REFUSAL_SENTENCE = 'Either try to reload the file or the file is corrupted.';

/** The reader keeps readable text beside edge-refusal notices. Whole-file `windowRefusal`
 *  instead replaces text and includes the known size. Expose the raw reason
 *  separately in `data-reader-refused` for diagnostics and tests. */
function edgeRefusal(word: string): HTMLElement {
  const line = el('div', { className: 'banner is-halt' }, EDGE_REFUSAL_SENTENCE);
  line.setAttribute('data-reader-refused', word);
  line.setAttribute('role', 'status');
  return line;
}

const clamp01 = (n: number): number => Math.min(1, Math.max(0, n));

/** End rail travel one target window before EOF to avoid requesting an empty
 *  window at `total`. Use target window size, not the growing loaded span,
 *  so the rail's byte range does not shrink during scrolling. Files within
 *  one target window have no scrub range. */
function scrubSpan(f: FileSpanView): number {
  return Math.max(0, f.total - WINDOW_TARGET_BYTES);
}

/** The visible-offset lookup includes spacers when locating the topmost visible window, or the rail would
 *  skip evicted regions. Strict overlap returns null when layout is unavailable,
 *  including zero jsdom geometry, rather than selecting a spurious first window.
 *  Callers then fall back to the span top. */
function visibleOffset(sc: HTMLElement | null): number | null {
  if (!sc) return null;
  const top = sc.scrollTop;
  const bottom = top + sc.clientHeight;
  for (const node of sc.querySelectorAll('[data-reader-window],[data-reader-spacer]')) {
    const e = node as HTMLElement;
    if (e.offsetTop < bottom && e.offsetTop + e.offsetHeight > top) {
      const raw = e.getAttribute('data-reader-window') ?? e.getAttribute('data-reader-spacer');
      const off = Number(raw);
      // Contiguous windows are in file order, making the first overlap topmost.
      if (Number.isFinite(off)) return off;
    }
  }
  return null;
}

/** The rail offset tracks the visible window's byte offset rather than `spanLo`, which stays
 *  fixed as the span grows or its first windows are evicted. Using the span
 *  top left the tag at `line 1 · 0%` at the end of a 900 KB file.
 *
 *  Clamp to `scrubSpan` so the fraction maps back through `offsetAt` to the
 *  same byte position. Otherwise a last window beyond the rail's range would
 *  defeat the no-op guard, and a motionless tap would discard the span and
 *  refetch an earlier position. */
function railOffset(f: FileSpanView, sc: HTMLElement | null): number {
  const seen = visibleOffset(sc);
  return Math.min(scrubSpan(f), Math.max(0, seen ?? spanLo(f)));
}

/** Normalize by `scrubSpan`, not `total`, to preserve `offsetAt` round trips
 *  and report 100% at the end of rail travel. */
function railFraction(f: FileSpanView, sc: HTMLElement | null): number {
  const span = scrubSpan(f);
  return span > 0 ? clamp01(railOffset(f, sc) / span) : 0;
}

function offsetAt(f: FileSpanView, fraction: number): number {
  return Math.round(clamp01(fraction) * scrubSpan(f));
}

/** The rail label shows percentage throughout a gesture, when the destination's line number
 *  is not yet known. Once settled, include the server's line number if supplied.
 *  Use the unclamped visible offset for that line: rail-range clamping could
 *  select an earlier window. A 100% rail position can therefore accompany the
 *  first line of the last visible window. */
function railLabel(
  f: FileSpanView, fraction: number, settled: boolean, sc: HTMLElement | null,
): string {
  const pct = `${Math.round(fraction * 100)}%`;
  const at = visibleOffset(sc) ?? spanLo(f);
  const from = (f.windows.find((w) => w.offset === at) ?? f.windows[0])?.first_line;
  return settled && from !== undefined ? `line ${from} · ${pct}` : pct;
}

/** The rail state holds gesture inputs refreshed outside the once-bound listeners so they use current
 *  file, resident and handlers. Weak keys allow discarded rail state to be collected. */
interface RailState {
  file: FileSpanView;
  modelId: string;
  h: ReaderHandlers;
  dragging: boolean;
  /** The drag origin records pointer-down coordinates and fraction for relative drags without an
   *  initial jump under the finger. */
  startY: number;
  startFraction: number;
  fraction: number;
}

const rails = new WeakMap<HTMLElement, RailState>();

/** Separate line rows and fixed gutters keep wrapped continuations aligned
 *  beside their number instead of beneath it. Windows are byte ranges, so
 *  boundary lines may be partial. Do not trim to whole lines: that would
 *  change the byte offset requested through the rail. */
function windowText(w: LoadedWindow): HTMLElement {
  if (w.text === undefined) return windowSpacer(w);
  const box = el('div', { className: 'text' });
  box.setAttribute('data-reader-text', '');
  // Identify windows by requested offset for redraw and lookup checks.
  box.setAttribute('data-reader-window', String(w.offset));
  const lines = w.text.split('\n');
  // A trailing newline terminates the final row without adding a blank row.
  if (lines.length > 1 && lines[lines.length - 1] === '') lines.pop();
  const from = w.first_line;
  lines.forEach((line, i) => {
    const row = el('div', { className: 'rline' });
    if (from !== undefined) {
      // Hide repeated gutter numbers from assistive technology. The rail
      // exposes the starting line separately.
      const n = el('span', { className: 'ln' }, String(from + i));
      n.setAttribute('data-reader-line', '');
      n.setAttribute('aria-hidden', 'true');
      row.appendChild(n);
    }
    row.appendChild(el('span', { className: 'lt' }, line));
    box.appendChild(row);
  });
  return box;
}

/** The window spacer preserves the measured height of evicted text to keep reading positions
 *  stable. Spacers contain nothing for assistive technology to read. The idle
 *  eviction pass supplies height. Do not estimate missing heights, because
 *  inaccurate spacers shift text during return scrolling. */
function windowSpacer(w: LoadedWindow): HTMLElement {
  const box = el('div', { className: 'text is-spacer' });
  box.setAttribute('data-reader-spacer', String(w.offset));
  box.setAttribute('aria-hidden', 'true');
  box.style.height = `${w.height ?? 0}px`;
  return box;
}

function windowWaiting(): HTMLElement {
  const w = el('div', { className: 'reader-wait' }, 'Loading this part of the file…');
  w.setAttribute('data-reader-loading', '');
  w.setAttribute('role', 'status');
  return w;
}

/** The whole-file refusal includes known nonzero size when no text can be displayed, distinguishing a
 *  nonempty binary from an empty file. Keep the operator-approved not-text
 *  explanation without additional prose about extensions. */
function windowRefusal(f: FileSpanView): HTMLElement {
  const box = el('div', { className: 'reader-refusal' });
  const word = f.refused ?? '';
  const line = el('div', { className: 'banner is-halt' }, readRefusalSentence(word));
  line.setAttribute('data-reader-refused', word);
  line.setAttribute('role', 'status');
  box.appendChild(line);
  if (f.total > 0) box.appendChild(el('p', { className: 'reader-note' }, `${fileSize(f.total)}.`));
  return box;
}

/** Combine percentage top with the opposite percentage translation of the
 *  positioned box, keeping the ball inside both track ends without measuring
 *  layout. Pixel placement would require dimensions unavailable before layout
 *  or in jsdom. Expose the fraction as `data-rail-at` for layout-free tests. */
function placeBall(rail: HTMLElement, fraction: number, label: string): void {
  const at = rail.querySelector('[data-reader-at]') as HTMLElement;
  const ball = rail.querySelector('[data-reader-ball]') as HTMLElement;
  const tag = rail.querySelector('[data-reader-tag]') as HTMLElement;
  const pct = clamp01(fraction) * 100;
  at.style.top = `${pct}%`;
  at.style.transform = `translateY(-${pct}%)`;
  ball.setAttribute('data-rail-at', clamp01(fraction).toFixed(4));
  ball.setAttribute('aria-valuenow', String(Math.round(pct)));
  ball.setAttribute('aria-valuetext', label);
  tag.textContent = label;
}

/** The helper marks loaded text stale while a rail gesture selects a different position. */
function markStale(reader: HTMLElement, stale: boolean): void {
  // A jump invalidates the whole loaded span, not just its first window.
  for (const text of reader.querySelectorAll('[data-reader-text]')) {
    text.classList.toggle('is-stale', stale);
  }
}

/** Build once per file and refresh inputs through `rails` so redraws cannot
 *  interrupt a held drag. Use slider semantics for the movable ball and opt it
 *  into target checks with `data-tap`: `role="slider"` alone is outside the
 *  selectors that enforce 44px targets. */
function buildRail(): HTMLElement {
  const rail = el('div', { className: 'rail' });
  rail.setAttribute('data-reader-rail', '');
  rail.appendChild(el('div', { className: 'track' }));

  // Position ball and tag together. Separate percentage translations with
  // different heights would misalign them.
  const at = el('div', { className: 'railat' });
  at.setAttribute('data-reader-at', '');
  const tag = el('span', { className: 'railtag' });
  tag.setAttribute('data-reader-tag', '');
  tag.setAttribute('aria-hidden', 'true');
  const ball = el('div', { className: 'ball' });
  ball.setAttribute('data-reader-ball', '');
  ball.setAttribute('data-tap', '');
  ball.setAttribute('role', 'slider');
  ball.setAttribute('tabindex', '0');
  ball.setAttribute('aria-label', 'Position in the file');
  ball.setAttribute('aria-orientation', 'vertical');
  ball.setAttribute('aria-valuemin', '0');
  ball.setAttribute('aria-valuemax', '100');
  at.append(tag, ball);
  rail.appendChild(at);

  /** Capture on the ball, not the rail: rail capture retargets moves away from
   *  the ball's handlers. See `pointerCapture` in `pointer.ts` for the guards. */
  const capture = pointerCapture(ball);

  /** Pixel travel is zero before layout and in jsdom. Refuse unmeasurable
   *  gestures instead of deriving offset zero and jumping to the file top on
   *  every touch. The confirmation slider uses the same guard. */
  const span = (): number => {
    const s = rail.clientHeight - ball.offsetHeight;
    return s > 0 ? s : 0;
  };

  /** Look up the current scroller rather than capturing it across reader redraws. */
  const scroller = (): HTMLElement | null =>
    (rail.parentElement?.querySelector('[data-reader-scroll]') as HTMLElement | null) ?? null;

  const ask = (st: RailState, offset: number): void => {
    // Compare against the visible position, not `spanLo`. After scrolling
    // inside the span, a motionless ball tap must still avoid a refetch.
    if (offset === railOffset(st.file, scroller())) return;
    st.h.onJumpTo(st.modelId, st.file.path, offset);
    // Clear the whole span because a distant jump does not abut loaded windows.
    // Retaining text would show a different file position below the rail.
    const reader = rail.parentElement;
    const body = reader?.querySelector('[data-reader-scroll]') as HTMLElement | null;
    body?.replaceChildren(windowWaiting());
    // Invalidate the signature after clearing text so the next render redraws it.
    const held = body ? readers.get(body) : undefined;
    if (held) held.drawn = null;
  };

  const onMove = (e: Event): void => {
    const st = rails.get(rail);
    if (!st || !st.dragging) return;
    const s = span();
    if (s <= 0) return;
    st.fraction = clamp01(st.startFraction + ((e as PointerEvent).clientY - st.startY) / s);
    placeBall(rail, st.fraction, railLabel(st.file, st.fraction, false, scroller()));
  };

  const finish = (e: Event): void => {
    const pe = e as PointerEvent;
    capture(pe.pointerId, false);
    const st = rails.get(rail);
    if (!st || !st.dragging) return;
    // Clear dragging before callbacks to prevent duplicate pointer-up requests.
    st.dragging = false;
    fallback.stop();
    const reader = rail.parentElement;
    if (reader) markStale(reader, false);
    ask(st, offsetAt(st.file, st.fraction));
  };

  const onCancel = (e: Event): void => {
    capture((e as PointerEvent).pointerId, false);
    const st = rails.get(rail);
    if (!st) return;
    st.dragging = false;
    fallback.stop();
    // Cancellation sends no jump. Restore the rail to the displayed text position.
    st.fraction = railFraction(st.file, scroller());
    placeBall(rail, st.fraction, railLabel(st.file, st.fraction, true, scroller()));
    const reader = rail.parentElement;
    if (reader) markStale(reader, false);
  };

  const fallback = documentFallback({ move: onMove, up: finish, cancel: onCancel });

  ball.addEventListener('pointerdown', (e) => {
    const st = rails.get(rail);
    if (!st || span() <= 0) return;
    const pe = e as PointerEvent;
    st.dragging = true;
    st.startY = pe.clientY;
    st.startFraction = railFraction(st.file, scroller());
    st.fraction = st.startFraction;
    const reader = rail.parentElement;
    if (reader) markStale(reader, true);
    if (!capture(pe.pointerId, true)) fallback.listen();
  });
  ball.addEventListener('pointermove', onMove);
  ball.addEventListener('pointerup', finish);
  ball.addEventListener('pointercancel', onCancel);

  // Provide keyboard navigation without pointer gestures or measurable geometry.
  ball.addEventListener('keydown', (e) => {
    const st = rails.get(rail);
    if (!st) return;
    const key = (e as KeyboardEvent).key;
    // Step by target window size, not the growing span, to keep key increments stable.
    const step = WINDOW_TARGET_BYTES;
    // Step from the visible position. Using span top would jump backwards after
    // the operator scrolled within the loaded span.
    const here = railOffset(st.file, scroller());
    const to = key === 'ArrowDown' || key === 'PageDown' ? here + step
      : key === 'ArrowUp' || key === 'PageUp' ? here - step
        : key === 'Home' ? 0
          : key === 'End' ? scrubSpan(st.file)
            : null;
    if (to === null) return;
    e.preventDefault();
    ask(st, Math.min(scrubSpan(st.file), Math.max(0, to)));
  });

  return rail;
}

/** Idle delay in ms before eviction. Restart on each scroll event so eviction
 *  and its same-frame scroll correction occur after momentum ends: writing
 *  `scrollTop` during iOS momentum interrupts the gesture. */
const READER_IDLE_MS = 150;

/** Update in place so redraws retain the pending idle timer's cancellation
 *  handle. Replacing state could leave an uncancellable timer running. */
interface ReaderState {
  file: FileSpanView;
  modelId: string;
  h: ReaderHandlers;
  /** The asked field retains the last requested offset after its answer to place waiting lines
   *  and prevent render-driven retries of unanswered offsets. */
  asked: number | null;
  /** Last drawn start, or null initially. A lower byte offset means text was
   *  prepended and requires scroll compensation. */
  drawnLo: number | null;
  /** Last body signature, or null when external changes invalidate it. */
  drawn: string | null;
  idle: ReturnType<typeof setTimeout> | null;
}

const readers = new WeakMap<HTMLElement, ReaderState>();

/** The body signature prevents unchanged multi-window DOM rebuilds during frequent app updates.
 *  Compare values, not object identity: transitions can allocate unchanged
 *  spans. Text length suffices because `admit` never overwrites loaded text
 *  at an existing offset, only refills spacers. Include offsets, line numbers
 *  and spacer heights for layout changes. Include waiting position and edge
 *  refusals so new banners render even when the windows remain unchanged. */
function bodySignature(file: FileSpanView, waiting: 'above' | 'below' | null): string {
  // Refusals display size, so another refusal for a growing file must update it.
  if (file.refused !== undefined) return `refused:${file.refused}/${file.total}`;
  // Empty spans always show the same waiting line, regardless of request state.
  if (file.windows.length === 0) return 'empty';
  const windows = file.windows.map((w) => (
    `${w.offset}/${w.first_line ?? ''}/${w.text === undefined ? `s${w.height ?? 0}` : `t${w.text.length}`}`
  ));
  return `${waiting ?? '-'}|${file.refusedTop ?? ''}|${file.refusedBottom ?? ''}|${windows.join(',')}`;
}

/** Prefetch within one viewport of either edge so text arrives before the
 *  reader runs out. Zero layout height establishes no edge: without the guard,
 *  jsdom or an unlaid-out reader could load the whole file without scrolling. */
const near = (s: HTMLElement): 'top' | 'bottom' | null => {
  if (s.clientHeight === 0) return null;
  if (s.scrollHeight - s.scrollTop - s.clientHeight <= s.clientHeight) return 'bottom';
  if (s.scrollTop <= s.clientHeight) return 'top';
  return null;
};

/** Choose the retained end by comparing viewport and document midpoints. */
const readerHalf = (s: HTMLElement): 'top' | 'bottom' =>
  (s.scrollTop + s.clientHeight / 2 < s.scrollHeight / 2 ? 'top' : 'bottom');

/** Keep `.reader-body` positioned so `offsetTop` is relative to the scroller,
 *  not the whole column. Strict overlap excludes zero-height, unlaid-out
 *  geometry instead of treating every spacer at the origin as visible. */
function visibleSpacerOffsets(sc: HTMLElement): number[] {
  const top = sc.scrollTop;
  const bottom = top + sc.clientHeight;
  const out: number[] = [];
  for (const node of sc.querySelectorAll('[data-reader-spacer]')) {
    const e = node as HTMLElement;
    if (e.offsetTop < bottom && e.offsetTop + e.offsetHeight > top) {
      out.push(Number(e.getAttribute('data-reader-spacer')));
    }
  }
  return out;
}

/** The height measurement runs on settled layout at idle, not during rendering. Report measurements
 *  through the state transition instead of mutating readonly windows. */
function measuredHeights(sc: HTMLElement): WindowHeight[] {
  const out: WindowHeight[] = [];
  for (const node of sc.querySelectorAll('[data-reader-window]')) {
    const e = node as HTMLElement;
    const offset = Number(e.getAttribute('data-reader-window'));
    if (Number.isFinite(offset) && e.offsetHeight > 0) out.push({ offset, height: e.offsetHeight });
  }
  return out;
}

/** Prioritize visible spacer refills over edge prefetch because the missing
 *  text is already in view. Rendering may start a load but only a scroll may
 *  retry an unanswered offset, avoiding repeated retries on unrelated updates.
 *
 *  Do not start a prepend without a gesture. Fresh spans start at their top,
 *  which does not imply intent to read backward. Automatic prepends after a
 *  rail jump would move the rail away from its chosen position. Allow automatic
 *  appends to fill a short viewport where no scroll is possible. Also finish
 *  pending prefix pieces without requiring another gesture. */
function maybeAsk(sc: HTMLElement, gesture: boolean): void {
  const st = readers.get(sc);
  if (!st) return;
  const file = st.file;
  // The opener owns the first request. An unanswered jump must not silently
  // become an offset-zero read just because the span is empty.
  if (file.windows.length === 0 || file.refused !== undefined) return;
  // Avoid overlapping requests for this file while its window is pending.
  if (file.loading === true) return;
  const edge = near(sc);
  const want = gesture || edge === 'bottom' || file.prefix.length > 0 ? edge : null;
  const off = nextRefill(file, visibleSpacerOffsets(sc)) ?? nextRequest(file, want);
  if (off === null || (!gesture && off === st.asked)) return;
  st.asked = off;
  st.h.onReadWindow(st.modelId, file.path, off);
}

/** Update from scroll events because scrolling schedules no app redraw and
 *  `frameAffectsView` excludes heartbeats. Synchronize stored rail fraction too,
 *  so the next drag starts at the visible position. During a rail drag, retain
 *  its selected fraction until release performs the jump. */
function placeRail(sc: HTMLElement): void {
  const st = readers.get(sc);
  if (!st) return;
  const rail = sc.parentElement?.querySelector('[data-reader-rail]') as HTMLElement | null;
  if (!rail) return;
  const rs = rails.get(rail);
  if (rs?.dragging === true) return;
  const fraction = railFraction(st.file, sc);
  if (rs) rs.fraction = fraction;
  placeBall(rail, fraction, railLabel(st.file, fraction, true, sc));
}

function onReaderScroll(sc: HTMLElement): void {
  const st = readers.get(sc);
  if (!st) return;
  placeRail(sc);
  if (st.idle !== null) clearTimeout(st.idle);
  st.idle = setTimeout(() => {
    const now = readers.get(sc);
    if (!now) return;
    now.idle = null;
    now.h.onReaderIdle(now.modelId, now.file.path, readerHalf(sc), measuredHeights(sc));
  }, READER_IDLE_MS);
  maybeAsk(sc, true);
}

/** Cancel eviction before replacing files so an old timer cannot evict new text. */
function stopReaderIdle(scope: Element | null): void {
  const sc = scope?.querySelector('[data-reader-scroll]') as HTMLElement | null;
  const st = sc ? readers.get(sc) : undefined;
  if (st?.idle != null) {
    clearTimeout(st.idle);
    st.idle = null;
  }
}

/** The reader renderer reuses rail nodes to preserve held gestures across redraws. Reuse the scroller
 *  to preserve scroll position instead of returning to the first line. */
function renderReader(
  slot: HTMLElement, view: { readonly modelId: string }, file: FileSpanView, h: ReaderHandlers,
): void {
  let reader = slot.firstElementChild as HTMLElement | null;
  if (!reader || reader.getAttribute('data-reader') !== file.path) {
    stopReaderIdle(reader);
    slot.replaceChildren();
    reader = el('div', { className: 'reader' });
    reader.setAttribute('data-reader', file.path);
    // Bind scrolling to the persistent scroller, not its replaceable contents.
    const scroller = el('div', { className: 'reader-body' });
    scroller.setAttribute('data-reader-scroll', '');
    scroller.addEventListener('scroll', () => onReaderScroll(scroller));
    reader.appendChild(scroller);
    slot.appendChild(reader);
  }

  const body = reader.querySelector('[data-reader-scroll]') as HTMLElement;
  let state = readers.get(body);
  if (!state) {
    state = { file, modelId: view.modelId, h, asked: null, drawnLo: null, drawn: null, idle: null };
    readers.set(body, state);
  }
  state.file = file;
  state.modelId = view.modelId;
  state.h = h;

  const st = reader.querySelector('[data-reader-rail]') as HTMLElement | null;
  const dragging = st !== null && rails.get(st)?.dragging === true;

  // Do not replace gesture state with text from the previous window during a drag.
  const above = file.loading === true && state.asked !== null && state.asked < spanLo(file);
  const signature = bodySignature(file, file.loading === true ? (above ? 'above' : 'below') : null);
  // Display changed answers immediately outside rail drags. Waiting for scroll
  // idle here would delay the text the operator is scrolling to read.
  if (!dragging && signature !== state.drawn) {
    if (file.refused !== undefined) {
      body.replaceChildren(windowRefusal(file));
      state.drawnLo = null;
    // Both initial opening and an unanswered jump can leave an empty span.
    } else if (file.windows.length === 0) {
      body.replaceChildren(windowWaiting());
      state.drawnLo = null;
    // Keep loaded text visible while fetching. Place waiting status at the
    // requested end so upward loading does not appear to happen below the text.
    } else {
      const lo = spanLo(file);
      const drawn = file.windows.map(windowText);
      if (file.loading === true) {
        if (above) drawn.unshift(windowWaiting());
        else drawn.push(windowWaiting());
      }
      // Keep refusal and waiting notices independently. Dead edges cannot be
      // requested by `nextRequest`, so their notices describe different edges.
      if (file.refusedTop !== undefined) drawn.unshift(edgeRefusal(file.refusedTop));
      if (file.refusedBottom !== undefined) drawn.push(edgeRefusal(file.refusedBottom));
      // Compensate for prepended height in the insertion frame to preserve the
      // reading position. Refilling an existing spacer preserves its room and
      // needs no prepend correction.
      const grewAbove = above || (state.drawnLo !== null && lo < state.drawnLo);
      const heightBefore = body.scrollHeight;
      body.replaceChildren(...drawn);
      if (grewAbove) body.scrollTop += body.scrollHeight - heightBefore;
      state.drawnLo = lo;
    }
    state.drawn = signature;
  }

  // Rail visibility is a usability threshold, independent of the request's
  // window size. Retain the positive-travel check even if current limits imply
  // it: changed limits must not create an immovable control.
  const needsRail = file.refused === undefined
    && file.total > RAIL_ABOVE_BYTES && scrubSpan(file) > 0;
  let rail = reader.querySelector('[data-reader-rail]') as HTMLElement | null;
  if (!needsRail) {
    rail?.remove();
    maybeAsk(body, false);
    return;
  }
  if (!rail) {
    rail = buildRail();
    reader.appendChild(rail);
  }
  const railState = rails.get(rail);
  const fraction = railState?.dragging === true ? railState.fraction : railFraction(file, body);
  rails.set(rail, {
    file, modelId: view.modelId, h,
    dragging: railState?.dragging === true,
    startY: railState?.startY ?? 0,
    startFraction: railState?.startFraction ?? fraction,
    fraction,
  });
  if (railState?.dragging !== true) placeBall(rail, fraction, railLabel(file, fraction, true, body));

  // After attachment, fill short viewports automatically. Otherwise there may
  // be no scrollable content to produce the gesture needed for another window.
  maybeAsk(body, false);
}

/** The reader renderer reuses the explorer reader in other screens, including app Source, to share
 *  span, loading, rail, eviction and DOM-identity behavior. */
export function renderReaderInto(
  slot: HTMLElement, modelId: string, file: FileSpanView, h: ReaderHandlers,
): void {
  renderReader(slot, { modelId }, file, h);
}

/** Cancel idle eviction before clearing so an old measurement cannot affect
 *  a subsequently opened file. */
export function clearReader(slot: HTMLElement): void {
  stopReaderIdle(slot);
  slot.replaceChildren();
}

const PATH_HINT = 'Return goes there. Escape puts the path back.';

/** The files renderer shares navigation, path input and shell between listing and reader modes
 *  so partially typed paths survive opening a file and returning. */
export function renderFiles(
  root: HTMLElement, view: FilesView, h: FilesHandlers, now: number = Date.now(),
): void {
  // Preserve inputs across redraws to retain text and the iOS keyboard.
  // Rebuild for another resident because its root and path draft are different.
  let shell = root.firstElementChild as HTMLElement | null;
  const fresh = !shell
    || shell.getAttribute('data-files-shell') === null
    || shell.getAttribute('data-files-model') !== view.modelId;

  if (fresh) {
    root.replaceChildren();
    // Bound the column to the viewport. Otherwise file height expands the
    // rail and moves its ball below the screen.
    shell = el('div', { className: 'files-column' });
    shell.setAttribute('data-files-shell', '');
    shell.setAttribute('data-files-model', view.modelId);

    const nav = el('div', { className: 'filesnav' });
    // Relabel the shared Back control without rebuilding the shell or path field.
    const back = el('button', { className: 'back-btn' });
    back.setAttribute('data-files-back', '');
    nav.appendChild(back);
    const title = el('div', { className: 'filestitle' });
    title.setAttribute('data-files-title', '');
    nav.appendChild(title);
    shell.appendChild(nav);

    // Update listing slots without rebuilding this input.
    const field = el('div', { className: 'field pathfield' });
    const glyph = el('span', { className: 'pathglyph' });
    glyph.setAttribute('data-files-glyph', '');
    glyph.setAttribute('aria-hidden', 'true');
    field.appendChild(glyph);
    const input = el('input') as HTMLInputElement;
    input.setAttribute('data-files-path', '');
    input.setAttribute('aria-label', 'Path');
    // Disable text corrections that would change case-sensitive paths.
    input.setAttribute('autocapitalize', 'off');
    input.setAttribute('autocorrect', 'off');
    input.setAttribute('autocomplete', 'off');
    input.setAttribute('spellcheck', 'false');
    field.appendChild(input);
    shell.appendChild(field);

    shell.appendChild(el('div', { className: 'hint-slot' }));
    shell.appendChild(el('div', { className: 'notice-slot' }));
    shell.appendChild(el('div', { className: 'entries-slot' }));
    shell.appendChild(el('div', { className: 'reader-slot' }));
    root.appendChild(shell);
  }

  const s = shell!;
  const input = s.querySelector('[data-files-path]') as HTMLInputElement;
  const glyph = s.querySelector('[data-files-glyph]') as HTMLElement;
  const hintSlot = s.querySelector('.hint-slot') as HTMLElement;

  // Write the displayed path only when it changes and the input is unfocused.
  // Preserve both active typing and submitted text awaiting an answer, so a
  // refusal leaves a correctable path. In reader mode, show the file's path
  // rather than its folder so the operator can edit it to a sibling filename.
  const here = view.file !== undefined ? view.file.path : view.path;
  const shown = s.getAttribute('data-files-shown');
  if (document.activeElement !== input && shown !== here) input.value = here;
  s.setAttribute('data-files-shown', here);
  s.setAttribute('data-files-mode', view.file !== undefined ? 'reader' : 'listing');

  // Keep the session-root glyph outside the input so it is never sent as path
  // text. Hide it for absolute paths, which are not spelled relative to `~`.
  const refreshGlyph = () => {
    const absolute = input.value.startsWith('/');
    glyph.textContent = absolute ? '' : input.value === '' ? '~' : '~/';
  };

  // Show keyboard help only during editing. Keep server errors visible in
  // preference to help until an update replaces them.
  const refreshHint = () => {
    hintSlot.replaceChildren();
    if (view.error !== undefined) {
      const line = el('div', { className: 'hint is-halt' });
      line.setAttribute('data-files-error', '');
      line.setAttribute('role', 'status');
      // Reads expose no nonce here, so key each dismissal by error appearance.
      // Clear the attempt when the error clears so an identical failure reappears.
      // Flex places the dismiss control at the row's end.
      let attempt = hintSlot.getAttribute('data-error-attempt');
      if (attempt === null) {
        attempt = String(++errorAttempts);
        hintSlot.setAttribute('data-error-attempt', attempt);
      }
      line.style.display = 'flex';
      line.style.alignItems = 'flex-start';
      const words = el('span', {}, view.error);
      words.style.flex = '1';
      line.appendChild(words);
      if (dismissible(line, `files-error:${attempt}:${view.path}:${view.error}`)) hintSlot.appendChild(line);
      return;
    }
    hintSlot.removeAttribute('data-error-attempt');
    if (document.activeElement === input) {
      const line = el('div', { className: 'hint' }, PATH_HINT);
      line.setAttribute('data-files-hint', '');
      hintSlot.appendChild(line);
    }
  };

  const restore = () => {
    input.value = here;
    refreshGlyph();
  };

  // Replace handlers on redraw to avoid accumulating listeners or retaining old paths.
  let committing = false;
  const commit = () => {
    committing = true;
    h.onOpenPath(view.modelId, input.value.trim());
    // Blur to dismiss the keyboard, but preserve submitted text on refusal.
    // The committing flag prevents blur restoration until the request is sent.
    input.blur();
    committing = false;
  };
  input.onkeydown = (ev: KeyboardEvent) => {
    if (ev.key === 'Enter') { ev.preventDefault(); commit(); }
    else if (ev.key === 'Escape') { ev.preventDefault(); restore(); }
  };
  input.oninput = () => { refreshGlyph(); };
  input.onfocus = () => { refreshHint(); };
  input.onblur = () => { if (!committing) restore(); refreshHint(); };
  // Back leaves the reader for its folder, and the listing for its conversation.
  const back = s.querySelector('[data-files-back]') as HTMLElement;
  const title = s.querySelector('[data-files-title]') as HTMLElement;
  if (view.file !== undefined) {
    // Back from the reader goes where the file was opened from, and says so.
    const label = view.readerBack ?? 'Files';
    back.replaceChildren(backLabel(label));
    back.setAttribute('data-files-back', 'files');
    title.textContent = view.file.path.slice(view.file.path.lastIndexOf('/') + 1);
    back.onclick = () => h.onReaderBack();
  } else {
    back.replaceChildren(backLabel('Chat'));
    back.setAttribute('data-files-back', 'chat');
    title.textContent = 'Files';
    back.onclick = () => h.onCloseFiles();
  }

  refreshGlyph();
  refreshHint();

  const noticeSlot = s.querySelector('.notice-slot') as HTMLElement;
  noticeSlot.replaceChildren();
  if (view.truncated !== undefined && view.truncated > 0) {
    // Report the omitted count so the operator can assess a partial listing.
    const line = el('div', { className: 'browse-notice' },
      `${view.truncated} more ${view.truncated === 1 ? 'name is' : 'names are'} not shown — this folder is larger than one listing carries.`);
    line.setAttribute('data-files-truncated', '');
    line.setAttribute('role', 'status');
    noticeSlot.appendChild(line);
  }
  const large = view.file !== undefined ? tooLargeLine(view.file) : null;
  if (large) noticeSlot.appendChild(large);

  const entriesSlot = s.querySelector('.entries-slot') as HTMLElement;
  const readerSlot = s.querySelector('.reader-slot') as HTMLElement;

  if (view.file !== undefined) {
    // Clear listing controls so hidden rows cannot remain reachable beneath the reader.
    entriesSlot.replaceChildren();
    renderReader(readerSlot, view, view.file, h);
    return;
  }
  stopReaderIdle(readerSlot);
  readerSlot.replaceChildren();

  // Listing rows hold no draft input. Rebuild from retained listing state so
  // failed reads leave the listing available instead of replacing it with an error.
  entriesSlot.replaceChildren();
  const parent = parentOf(view.path);
  if (parent !== null) entriesSlot.appendChild(upRow(view, parent, h));
  for (const e of view.entries) entriesSlot.appendChild(entryRow(view, e, now, h));

  if (view.loading === true) {
    const wait = el('div', { className: 'browse-loading' }, 'Loading…');
    wait.setAttribute('role', 'status');
    entriesSlot.appendChild(wait);
  } else if (view.entries.length === 0 && view.error === undefined) {
    // Distinguish a loaded empty folder from a screen that failed to render.
    const none = el('div', { className: 'browse-loading' }, 'Nothing in this folder.');
    none.setAttribute('data-files-empty', '');
    entriesSlot.appendChild(none);
  }
}

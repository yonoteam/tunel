import { dismissible, el, relativeTime } from './parts.js';
import { documentFallback, pointerCapture } from './pointer.js';
import {
  nextRefill, nextRequest, spanLo,
  type LoadedWindow, type Span, type WindowHeight,
} from './reader-span.js';
import { RAIL_ABOVE_BYTES, WINDOW_TARGET_BYTES } from './reader-limits.js';
import type { FileEntry } from '../frame-body.js';
import { readRefusalSentence } from '../model/refusals.js';

const SVG_NS = 'http://www.w3.org/2000/svg';

/** A minimal inline icon. Built with the SVG namespace directly for the reason
 *  `browse.ts` gives — `document.createElement` on an SVG tag name produces an
 *  unknown HTML element rather than a real, rendering one — and kept here
 *  rather than shared because that copy is private to its own module. */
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

/** The contiguous run of one file's text the reader holds, and enough about
 *  the whole file for the rail to size and place itself.
 *
 *  A `Span` — `views/reader-span.ts`, whose rules the model applies to the
 *  same run — plus the two things only a screen has: why a file was not drawn
 *  at all, and whether another window is in flight. Extended rather than
 *  restated so that `spanLo` and the rest can be called on what is drawn; a
 *  second declaration of the shape would be a second thing to keep in step,
 *  and the view is where the span's arithmetic is actually applied.
 *
 *  **Without `modelId`**, which the span carries and this does not: the
 *  session is `FilesView.modelId`, one screen away, and a second copy of an
 *  id is a second thing that can disagree. `Readonly` is belt and braces —
 *  every field of `Span` is already declared that way, and this says so at
 *  the boundary a renderer reads.
 *
 *  The wire's own spelling survives inside each window, `first_line` included,
 *  so nothing is renamed on the way in and a mis-translation has nowhere to
 *  happen. What is *not* here any more is a single `offset`/`length`/`text`:
 *  the reader holds several windows at once, and a top-level offset would name
 *  whichever one was answered last rather than where the reader is.
 *
 *  **`total` and the span's own top are the rail's whole geometry.** The ball
 *  is placed from them and from nothing measured, which is what lets the
 *  placement be asserted where jsdom reports zero for every rect.
 *
 *  `first_line` is absent above the server's line-count ceiling, and absent
 *  rather than zero because a 1-based line number has no value meaning
 *  "unknown". Where it is missing the reader shows how far through the file it
 *  is instead of a number it was not given.
 *
 *  `refused` is set *instead of* any text, and is an open string: the sentence
 *  a person reads is chosen here, so a word this build has never seen still
 *  gets one rather than reaching the operator as a fragment of the protocol.
 *  A refusal at the *edge* of a span that has text is not this — it is
 *  `deadTop`/`deadBottom` plus `refusedTop`/`refusedBottom` inside the span,
 *  and the text stays on screen; that edge gets the operator's own sentence
 *  (`EDGE_REFUSAL_SENTENCE` below), drawn beside the text rather than in
 *  place of it. */
export interface FileSpanView extends Readonly<Omit<Span, 'modelId'>> {
  /** Why the file was not drawn at all, in the server's machine word. */
  readonly refused?: string;
  /** A window has been asked for and not yet answered. */
  readonly loading?: boolean;
}

/** A directory inside one resident's own working directory, as the phone reads
 *  it.
 *
 *  `path` is **relative to the session root**, and `''` is the root itself —
 *  the empty string is a legitimate value here rather than a missing one, which
 *  is why nothing in this file treats it as "not loaded yet". `loading` is what
 *  says that, and it exists because an empty directory and a read still in
 *  flight are otherwise the same screen.
 *
 *  `file` is what turns this screen into the reader: present, the window it
 *  carries is drawn in place of the listing, and the listing's own fields are
 *  left alone underneath so going back does not re-fetch.
 *
 *  `entries` arrive **already ordered** — folders then files, each
 *  alphabetically — and already capped. The order is the server's because the
 *  cap is applied to it: a listing re-sorted here would be a different listing
 *  from the one that was cut. Nothing in this file sorts.
 */
export interface FilesView {
  readonly modelId: string;
  readonly path: string;
  readonly entries: readonly FileEntry[];
  /** The file being read, or absent for the directory listing. */
  readonly file?: FileSpanView;
  /** How many names the server left out of a capped listing. Absent when
   *  nothing was left out, never zero. */
  readonly truncated?: number;
  /** Why the read failed, in the server's own words. The app never computes
   *  containment — `resolve_within` is the single interpreter of a
   *  device-supplied path — so a refusal is that answer rendered, not a
   *  judgement made here. */
  readonly error?: string;
  /** A read has been asked for and not yet answered. */
  readonly loading?: boolean;
}

/** What this screen asks for, and what decides which answer comes back.
 *
 *  **The control plane resolves by what the path names**, not by whether an
 *  offset was sent. A path naming a directory is answered with a
 *  `file_listing`; a path naming a regular file is answered with a
 *  `file_window`, at offset 0 when none was given and at the offset given when
 *  one was. `offset` therefore means only what it reads as — where in the file
 *  to start — and is not the kind of question being asked.
 *
 *  The two asks are still two members here rather than one with a flag,
 *  because a row already knows which of them it is: a folder row wants names
 *  and a file row wants the top of the text, and saying so at the call site is
 *  what makes the intent readable. What a caller must **not** read into them
 *  is a guarantee about the answer's shape — the server decides that from the
 *  filesystem, and a row can be tapped after the thing it named has changed
 *  underneath it.
 */
export interface FilesHandlers {
  /** List a directory: sent with no `offset`, for a path a row has already
   *  said is one. */
  onListDir(modelId: string, path: string): void;
  /** Read a window of one file, from `offset` — `0` for the top, which is
   *  what a file row asks for. */
  onReadFile(modelId: string, path: string, offset: number): void;
  /** Show one file as the document it is, rather than as its text: a PDF,
   *  handed to the engine's own viewer. A row tap never reaches this for a
   *  page: a page opens as an app.
   *
   *  Carries the size the row is already displaying, because the screen this
   *  opens needs it before anything comes back — to say how big the thing
   *  being opened is, and to refuse a file over the server's own preview
   *  ceiling without spending a round trip on a refusal the wire cannot
   *  express.
   *
   *  Which rows call this is decided here and not offered to the operator:
   *  that is their decision, taken from their phone, and a per-file choice
   *  would be a different one. */
  onPreview(modelId: string, path: string, total: number): void;
  /** Open the tapped row as an app framed on its own origin: a page, which
   *  `tunel-cp` opens as a static app rooted at its folder, or a folder's
   *  `tunel-app.toml`. `path` is the row's own path in both cases. */
  onOpenApp(modelId: string, path: string): void;
  /** Go somewhere else in the file already open: the rail, carried and let go.
   *
   *  Separate from `onReadFile` because the two make different promises about
   *  the answer. A row's path may name anything by the time it is tapped, and
   *  the control plane decides; this one names a byte offset inside the file
   *  on screen, so a window is the only thing it can come back as — and what
   *  the reader holds is thrown away to make room for it, since a window from
   *  the far side of a file joins on to nothing. */
  onJumpTo(modelId: string, path: string, offset: number): void;
  /** Extend the span already on screen, at `offset` — the window above it, the
   *  window below it, or one inside it whose text was dropped.
   *
   *  Raised by scrolling and by nothing anyone taps: this is what makes a file
   *  of a few windows readable without the rail at all. Separate from
   *  `onJumpTo` in the way that decides what happens to the answer — this one
   *  names an offset that abuts what is held and joins on to it, where a jump
   *  lands somewhere else and the span is thrown away to receive it. */
  onReadWindow(modelId: string, path: string, offset: number): void;
  /** The reader has stopped moving: `keepNear` is the end of the span the
   *  operator is at, and `heights` is what each drawn window measured.
   *
   *  This is the only thing that takes text away, and it is raised only from
   *  stillness. Dropping a window moves everything below it, and the scroll
   *  position has to be put back in the same frame — a write to `scrollTop`
   *  during an iOS momentum scroll stops the gesture dead under the finger.
   *
   *  The heights travel with the ask rather than being written back onto the
   *  windows: what a screen is given is readonly all the way down, so the one
   *  thing only a laid-out screen knows is reported to the state that holds the
   *  span instead of being applied in place. */
  onReaderIdle(
    modelId: string, path: string, keepNear: 'top' | 'bottom',
    heights: readonly WindowHeight[],
  ): void;
  /** Go to a path the operator typed or pasted, whose kind **this view does not
   *  know**. A row carries its own `kind` and so picks one of the two asks
   *  above; a typed path carries nothing, and guessing from its text (an
   *  extension, a trailing slash) is a guess about somebody else's filesystem.
   *
   *  So the ask is handed up whole and undecided, and **one ask is all it
   *  takes**: sent with no offset, the server resolves the path against the
   *  filesystem and answers with a listing or with the top of the file. There
   *  is nothing here to probe and nothing to retry — an earlier contract made
   *  the app ask for a listing and re-ask on the error it came back with, which
   *  cost two round trips and put a refusal on screen for the most ordinary
   *  thing a person does with a path field. */
  onOpenPath(modelId: string, path: string): void;
  onCloseFiles(): void;
}

/** What the reader itself asks for, and nothing else: the part of
 *  `FilesHandlers` a screen drawing a reader outside the explorer — the app
 *  screen's Source — has to supply. */
export type ReaderHandlers = Pick<FilesHandlers, 'onJumpTo' | 'onReadWindow' | 'onReaderIdle'>;

const SIZE_UNITS = ['B', 'KB', 'MB', 'GB', 'TB'];

/** A file's size as a phone shows it: three significant figures at most, and
 *  never a decimal point on a number large enough not to need one — `8.4 KB`,
 *  `41 KB`, `2.1 MB`. */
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

/** Joins a listed name onto the path it was listed under, both relative to the
 *  session root. The control plane re-resolves whatever this produces against
 *  that root, so a malformed join is a refusal rather than a way out of it. */
function childPath(path: string, name: string): string {
  return path === '' ? name : `${path}/${name}`;
}

/** The directory one above `path`, or `null` at the session root — where there
 *  is deliberately nothing above. Text only: dropping the last segment of a
 *  relative path cannot leave the root it is relative to, and the containment
 *  that matters is decided in Rust either way. */
function parentOf(path: string): string | null {
  if (path === '') return null;
  const cut = path.lastIndexOf('/');
  return cut === -1 ? '' : path.slice(0, cut);
}

/** The names a tap opens as a document instead of as text.
 *
 *  An extension and not a sniff: the app has no bytes to look at when the row
 *  is tapped, and the server decides what a file really is when it opens it —
 *  only a file whose first bytes are a PDF's is answered at all. What this
 *  decides is only which screen the tap opens.
 *
 *  Compared case-insensitively, because nothing about a filesystem says a name
 *  is lower case, and matched as a suffix after a dot so that a file merely
 *  called `htmlish` is still text. */
const PREVIEWABLE = ['.html', '.htm', '.pdf'];

function previewable(name: string): boolean {
  const lower = name.toLowerCase();
  return PREVIEWABLE.some((ext) => lower.endsWith(ext));
}

/** The rows a tap opens as an app: a page, which `tunel-cp` opens as a static
 *  app rooted at its folder, and a folder's manifest, which opens the folder.
 *  A PDF previews but is no app. The manifest is matched by its exact name,
 *  as `tunel-cp` matches it. A path link in a reply follows the same rule
 *  (`onOpenPathLink` in `app.ts`). */
export function opensAsApp(name: string): boolean {
  const lower = name.toLowerCase();
  return lower.endsWith('.html') || lower.endsWith('.htm') || name === APP_MANIFEST;
}

/** The file whose presence makes a folder an app. */
export const APP_MANIFEST = 'tunel-app.toml';

/** One row of the listing, as a stretched hit target rather than a bare button:
 *  the row carries `data-entry`/`data-kind` and `.rowhit` is the real control,
 *  which is the shape the session list and the launch picker already use and
 *  the shape `app.css` already styles. */
function entryRow(view: FilesView, e: FileEntry, now: number, h: FilesHandlers): HTMLElement {
  // Every kind that is not `dir` is drawn as a file. `kind` is an open string
  // on the wire, and a name the operator cannot see at all is a worse answer
  // than a row whose icon is wrong.
  const isDir = e.kind === 'dir';
  const path = childPath(view.path, e.name);

  const row = el('div', { className: `dirrow ${isDir ? 'is-dir' : 'is-file'}` });
  row.setAttribute('data-entry', e.name);
  row.setAttribute('data-kind', isDir ? 'dir' : 'file');

  // A page or a manifest opens as an app, and a PDF as the document it is.
  // Decided from the name the row is already showing — see `opensAsApp` and
  // `previewable` — and not from anything about the file's contents, which
  // this end has never seen. The operator: "simply tapping the file opens the
  // app view."
  const asApp = !isDir && opensAsApp(e.name);
  const asDocument = !isDir && !asApp && previewable(e.name);

  const hit = el('button', { className: 'rowhit' });
  hit.setAttribute('aria-label', `${isDir || asApp ? 'Open' : asDocument ? 'View' : 'Read'} ${e.name}`);
  // A folder asks for the names inside it; a file asks for the first window of
  // its text. The `0` is where in the file to start and nothing more: the
  // server answers by what the path names, so a file row would be read as a
  // file without it. It is spelled anyway, because the top of the file is what
  // this tap means and a default is not a statement.
  //
  // An app asks for neither: the row's own path goes up, and the app screen it
  // opens carries Source for the text. A document is its own ask, signed,
  // answered with a URL rather than with bytes on this session; the size goes
  // with it because the screen it opens needs a number the answer does not
  // carry.
  hit.onclick = () => (isDir ? h.onListDir(view.modelId, path)
    : asApp ? h.onOpenApp(view.modelId, path)
      : asDocument ? h.onPreview(view.modelId, path, e.size)
        : h.onReadFile(view.modelId, path, 0));
  row.appendChild(hit);

  row.appendChild(isDir ? folderIcon() : fileIcon());

  const main = el('div', { className: 'main' });
  main.appendChild(el('div', { className: 'name' }, e.name));

  const meta = el('div', { className: 'meta' });
  const parts: string[] = [];
  // A size on files only: a directory's own size is whatever the filesystem
  // reports for the directory itself, which is not a count of what is inside
  // and reads as a lie next to a folder's name.
  if (!isDir) parts.push(fileSize(e.size));
  // 0 is what the server sends where it could not stat the entry — a dangling
  // link, a permission problem — and a confident "19675 days ago" for that is
  // worse than saying nothing.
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

/** The row that goes back up one directory. Absent at the session root, where
 *  there is nothing above: the explorer is rooted at one resident's own working
 *  directory and that is the whole of what it can reach. */
function upRow(view: FilesView, parent: string, h: FilesHandlers): HTMLElement {
  const row = el('div', { className: 'dirrow is-up' });
  const hit = el('button', { className: 'rowhit' });
  hit.setAttribute('data-files-up', '');
  hit.setAttribute('aria-label', 'Up one folder');
  hit.onclick = () => h.onListDir(view.modelId, parent);
  row.appendChild(hit);
  row.appendChild(upIcon());
  const main = el('div', { className: 'main' });
  // The name of where it goes, not the word "up": the frame labels it with the
  // parent, and at the top of the tree that parent is the resident's own
  // directory, which this screen calls `~` everywhere else.
  const label = parent === '' ? '~' : parent.slice(parent.lastIndexOf('/') + 1);
  main.appendChild(el('div', { className: 'name is-up' }, label));
  row.appendChild(main);
  return row;
}


/* ---------------------------------------------------------------------------
 * The reader: one window of a file's text, and the rail that moves through it.
 * ------------------------------------------------------------------------- */

/** How many times a red line has appeared under the path field since the page
 *  loaded. Each appearance is numbered so a dismissal belongs to that one: the
 *  key a line is put away under has to change when the error comes back after
 *  being cleared, and nothing on this screen carries a nonce to do it. */
let errorAttempts = 0;

/** What the operator is told when the *edge* of a span already holding text
 *  runs into a refusal — a later window turning out not to be text, most
 *  commonly. The operator's own words, used exactly as given: not looked up
 *  by the server's machine word the way `readRefusalSentence` is, because
 *  every reason the reader can meet here answers to the same one sentence
 *  and the same one next step. */
const EDGE_REFUSAL_SENTENCE = 'Either try to reload the file or the file is corrupted.';

/** The banner drawn at the end of a held span the server would not extend.
 *
 *  Distinct from `windowRefusal`: there is nothing else on screen, so that
 *  screen also gives the file's size and, for `not_text`, why an extension
 *  does not save it. Here the reader has already shown the operator the file
 *  is real and readable up to this point, so the banner says only the one
 *  sentence and sits beside the text rather than replacing it. `word` still
 *  lands on `data-reader-refused`, for the same reason it does on
 *  `windowRefusal`'s banner — a screen or a test can tell *why* without
 *  parsing prose meant for a person. */
function edgeRefusal(word: string): HTMLElement {
  const line = el('div', { className: 'banner is-halt' }, EDGE_REFUSAL_SENTENCE);
  line.setAttribute('data-reader-refused', word);
  line.setAttribute('role', 'status');
  return line;
}

const clamp01 = (n: number): number => Math.min(1, Math.max(0, n));

/** The offsets a window can actually start at, top to bottom. One window's
 *  worth short of `total`, and not `total` itself: the last window begins
 *  there, so a ball carried to the bottom of the rail asks for that offset
 *  rather than for the end of the file, which is answered with an empty window
 *  and nothing to read. Sized by what a read comes back with rather than by
 *  what is on screen — the span grows as the reader scrolls, and a travel that
 *  shrank under it would be a control whose bottom moved while a thumb was on
 *  it. Zero when the whole file is inside one window, where there is nothing
 *  to scrub between. */
function scrubSpan(f: FileSpanView): number {
  return Math.max(0, f.total - WINDOW_TARGET_BYTES);
}

/** Which piece of the file the reader is actually looking at: the offset of the
 *  topmost window overlapping the scroller's viewport, or `null` where that
 *  cannot be measured.
 *
 *  Spacers count. An evicted window still holds its place in the file, and a
 *  reader whose top-most visible piece has had its text dropped is no less
 *  *there* — leaving spacers out would make the ball jump over every evicted
 *  region.
 *
 *  `null` and not a guess when nothing can be measured: before layout, and
 *  under jsdom, every offset and every height is zero, and the strict overlap
 *  test below returns nothing rather than returning the first window on the
 *  reasoning that everything is at the origin. Callers fall back to the top of
 *  the span, which is what this whole file did before the reader learned to
 *  hold more than one window. */
function visibleOffset(sc: HTMLElement | null): number | null {
  if (!sc) return null;
  const top = sc.scrollTop;
  const bottom = top + sc.clientHeight;
  for (const node of sc.querySelectorAll('[data-reader-window],[data-reader-spacer]')) {
    const e = node as HTMLElement;
    if (e.offsetTop < bottom && e.offsetTop + e.offsetHeight > top) {
      const raw = e.getAttribute('data-reader-window') ?? e.getAttribute('data-reader-spacer');
      const off = Number(raw);
      // Document order is file order, so the first overlap is the topmost one.
      if (Number.isFinite(off)) return off;
    }
  }
  return null;
}

/** Where the ball points, in bytes.
 *
 *  **Where the reader is, not where the span begins.** Those were the same
 *  fact while the reader held exactly one window; they stopped being the same
 *  fact when the span started growing downward as the operator scrolls, since
 *  eviction blanks a window's text without moving the span's start. Reading
 *  `spanLo` here left the ball pinned at the top of the track and the tag
 *  reading `line 1 · 0%` at the last line of a 900 KB file — the second
 *  control, on exactly the files it is kept for, saying something false about
 *  where its own reader had got to.
 *
 *  Clamped into `scrubSpan`, which is what keeps this the **exact inverse of
 *  `offsetAt`**. The last window of a file begins past the last offset a ball
 *  can ask for, so without the clamp a reader at the end of the file reports a
 *  position `offsetAt` can never return — and `ask`'s no-op guard, which
 *  compares the two, stops firing. What that costs is not cosmetic: a *tap* on
 *  the ball, a finger down and up with no travel, would throw the span away
 *  and refetch further up the file, walking the reader off what they were
 *  reading one tap at a time. */
function railOffset(f: FileSpanView, sc: HTMLElement | null): number {
  const seen = visibleOffset(sc);
  return Math.min(scrubSpan(f), Math.max(0, seen ?? spanLo(f)));
}

/** Where the ball sits, over the travel above.
 *
 *  Over `scrubSpan` and not over `total`, for the reason `railOffset` gives:
 *  the inverse of `offsetAt` is load-bearing. It also makes the percentage
 *  beside the ball truthful — at the foot of a file the reader is at the end
 *  of it, not at whatever fraction one window short of the end happens to be. */
function railFraction(f: FileSpanView, sc: HTMLElement | null): number {
  const span = scrubSpan(f);
  return span > 0 ? clamp01(railOffset(f, sc) / span) : 0;
}

/** Which window a ball at `fraction` is asking for. */
function offsetAt(f: FileSpanView, fraction: number): number {
  return Math.round(clamp01(fraction) * scrubSpan(f));
}

/** What the tag beside the ball says.
 *
 *  A percentage always, since it is the one thing that is true at every size
 *  of file; the line number in front of it only where the server counted. Mid
 *  gesture there is no line number to give at all — which line the ball is
 *  over is a fact only the next window can supply — so the tag falls back to
 *  the percentage, which is exactly what the drawn frame shows.
 *
 *  The line comes from the window the reader can *see*, taken from
 *  `visibleOffset` unclamped rather than from `railOffset`: the clamp exists
 *  to keep the ball's arithmetic invertible, and applying it to the line
 *  number would have the tag name a line one window above the one at the top
 *  of the gutter. The percentage may read 100% beside the first line of the
 *  last window; that is the ball at the foot of its travel and the tag naming
 *  what is on screen, and both are true. */
function railLabel(
  f: FileSpanView, fraction: number, settled: boolean, sc: HTMLElement | null,
): string {
  const pct = `${Math.round(fraction * 100)}%`;
  const at = visibleOffset(sc) ?? spanLo(f);
  const from = (f.windows.find((w) => w.offset === at) ?? f.windows[0])?.first_line;
  return settled && from !== undefined ? `line ${from} · ${pct}` : pct;
}

/** Everything a bound gesture needs that changes between renders.
 *
 *  Held beside the rail rather than captured in the listeners' closure: the
 *  rail is built once per file and the listeners with it, while `file`,
 *  `modelId` and the handlers are re-supplied on every render — a closure over
 *  the first render's values would keep asking the first render's questions.
 *  A `WeakMap` so a rail that is thrown away takes its state with it. */
interface RailState {
  file: FileSpanView;
  modelId: string;
  h: ReaderHandlers;
  dragging: boolean;
  /** Where the finger went down, and where the ball was when it did. A drag is
   *  relative — the ball does not jump under the thumb that grabbed it. */
  startY: number;
  startFraction: number;
  fraction: number;
}

const rails = new WeakMap<HTMLElement, RailState>();

/** The text of one window, one element per line.
 *
 *  A row per line rather than one pre-wrapped block with the numbers inlined,
 *  because the reader wraps: an inline gutter puts the number in the middle of
 *  the previous line's overflow, and every continuation line starts under the
 *  gutter instead of beside it. A flex row with a fixed gutter keeps a wrapped
 *  line aligned with the one above it.
 *
 *  A window is a slice of bytes and not a slice of lines, so the first and
 *  last lines are usually cut mid-word. That is deliberate and is not repaired
 *  here — trimming to a line boundary would move the offset the rail just
 *  asked for, and the rail would no longer be pointing where the text came
 *  from. */
function windowText(w: LoadedWindow): HTMLElement {
  if (w.text === undefined) return windowSpacer(w);
  const box = el('div', { className: 'text' });
  box.setAttribute('data-reader-text', '');
  // Which piece of the file this is, so a rebuilt body can be told from a
  // stale one and a window can be found again by the offset that asked for it.
  box.setAttribute('data-reader-window', String(w.offset));
  const lines = w.text.split('\n');
  // A trailing newline ends the last line; it does not begin an empty one.
  if (lines.length > 1 && lines[lines.length - 1] === '') lines.pop();
  const from = w.first_line;
  lines.forEach((line, i) => {
    const row = el('div', { className: 'rline' });
    if (from !== undefined) {
      // Hidden from a screen reader: read aloud, a number in front of every
      // line turns a file into a list of numerals. The line the window starts
      // on is announced once, by the rail.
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

/** An evicted window: the room its text held, and nothing else.
 *
 *  Empty and hidden from a screen reader, because there is nothing here to
 *  read — the height is the whole point. A span that shrank when its text was
 *  dropped would slide the file under a thumb that was resting on it, and a
 *  reader who scrolls back up would find the words somewhere other than where
 *  they left them.
 *
 *  `height` is measured by the same idle pass that evicts, so a window without
 *  one is not a window this reader produced. Nothing is guessed in its place:
 *  a wrong guess moves the file, which is the one thing a spacer exists to
 *  prevent. */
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

/** The screen a file that is not text gets. The size is worth saying here and
 *  nowhere else: on a refusal it is the only fact about the file left, and it
 *  is what tells "a 24 KB PNG" from "an empty file the probe could not read".
 *  No sentence about why an extension does not save it: "Not a text file." is
 *  the whole answer the operator approved. */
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

/** Puts the ball, and the tag that follows it, at `fraction` of the rail.
 *
 *  A percentage of the rail's own height plus a `translateY` of the same
 *  percentage of the ball's, so the ball's *top* is at 0% at rest and its
 *  *bottom* is at 100% at the end — inside the track at both ends without any
 *  script ever measuring anything. A `top` in pixels would need the rail's
 *  height, which is the one number jsdom will not give and a control drawn
 *  before layout does not have either.
 *
 *  `data-rail-at` is the same fraction as a number, so where the ball is can
 *  be asserted where a computed position cannot be read at all. */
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

/** Marks the text as no longer describing where the ball is. Set while a
 *  gesture is in flight, since the words on screen are the window the finger
 *  has already left. */
function markStale(reader: HTMLElement, stale: boolean): void {
  // Every window, not the first: the whole span is text the finger has left.
  for (const text of reader.querySelectorAll('[data-reader-text]')) {
    text.classList.toggle('is-stale', stale);
  }
}

/** Builds the rail and binds the one gesture on it.
 *
 *  Built once per file and re-pointed afterwards through `rails`, so a
 *  heartbeat's re-render cannot take the ball out from under a finger that is
 *  holding it.
 *
 *  The ball is a `role="slider"` and not a `<button>` — a button that is
 *  dragged is a lie to anything reading the page — which puts it outside every
 *  selector `assertTargets` uses except `[data-tap]`, the opt-in that exists
 *  for exactly this. Without that attribute the ball would be the one control
 *  on the screen the 44px rule never measures. */
function buildRail(): HTMLElement {
  const rail = el('div', { className: 'rail' });
  rail.setAttribute('data-reader-rail', '');
  rail.appendChild(el('div', { className: 'track' }));

  // One positioned box carrying both, so the tag cannot drift away from the
  // ball: two elements placed by the same percentage of different heights do
  // not stay level with each other.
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

  /** Taken on the ball and not on the rail — see `pointerCapture`'s note in
   *  `pointer.ts`. */
  const capture = pointerCapture(ball);

  /** How far the ball can travel, in px. Zero before anything is laid out, and
   *  zero forever under jsdom. A rail with no span cannot say where a finger
   *  carried the ball, so it **refuses the gesture** rather than computing a
   *  fraction from a height it does not have — the arithmetic on a zero span
   *  answers 0, and asking for offset 0 would throw the reader back to the top
   *  of the file on every touch. `slider.ts` refuses on the same reasoning for
   *  the same reason. */
  const span = (): number => {
    const s = rail.clientHeight - ball.offsetHeight;
    return s > 0 ? s : 0;
  };

  /** The scroller beside this rail, or `null` before the reader is in the
   *  document. Looked up each time rather than captured: the rail outlives a
   *  re-render and the body inside it is rebuilt whenever what it draws
   *  changes. */
  const scroller = (): HTMLElement | null =>
    (rail.parentElement?.querySelector('[data-reader-scroll]') as HTMLElement | null) ?? null;

  const ask = (st: RailState, offset: number): void => {
    // Where the ball already is, so this is a gesture that ended where it
    // started. Against `railOffset` and not `spanLo`: the ball reports where
    // the reader is, and a guard comparing against the top of the span would
    // pass a zero-movement tap straight through the moment the two diverged —
    // which, since the span grows downward as the operator scrolls, is as soon
    // as they have read anything.
    if (offset === railOffset(st.file, scroller())) return;
    st.h.onJumpTo(st.modelId, st.file.path, offset);
    // The whole span goes, not the first window of it: a jump lands somewhere
    // that does not abut what is held, so none of it is what the ball now
    // points at, and text left underneath would be text from another part of
    // the file.
    const reader = rail.parentElement;
    const body = reader?.querySelector('[data-reader-scroll]') as HTMLElement | null;
    body?.replaceChildren(windowWaiting());
    // The body no longer holds what the last render drew, so the next one may
    // not decide it has nothing to do — this took the text away from under it.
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
    // Cleared first, so a stray second `pointerup` finds nothing left to fire.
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
    // Back to the window that is actually on screen: a cancelled gesture asked
    // for nothing, so a ball left where the finger was would be pointing at a
    // part of the file the text below it does not come from.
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

  // The path for anyone who cannot perform the gesture — and the one that
  // works where a span cannot be measured, since it moves by whole windows
  // rather than by a fraction of a height. A control that answers only a
  // finger is not a safeguard, it is a wall.
  ball.addEventListener('keydown', (e) => {
    const st = rails.get(rail);
    if (!st) return;
    const key = (e as KeyboardEvent).key;
    // One window per press, sized by what a read comes back with rather than
    // by how much of the file is loaded: a span grown by scrolling would
    // otherwise make each press jump further than the last.
    const step = WINDOW_TARGET_BYTES;
    // From where the reader is, for the reason the guard above uses the same
    // number: stepping from the top of the span would send an operator who has
    // scrolled half a file back to near its beginning on one press of a key
    // whose whole meaning is "one window further on".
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

/** How long the scroller must be still before any text may be taken away.
 *
 *  Eviction moves what is above the viewport, and the scroll position has to be
 *  put back in the same frame — a write to `scrollTop` during an iOS momentum
 *  scroll stops the gesture dead under the finger. Every scroll event restarts
 *  this, so a long flick evicts once where it comes to rest rather than at
 *  every step on the way. */
const READER_IDLE_MS = 150;

/** Everything the one scroll listener needs that changes between renders, and
 *  the timer it must not lose.
 *
 *  Updated in place rather than replaced each render, unlike the rail's state
 *  above: a pending idle timer's handle lives here, and a fresh object per
 *  render would drop the handle while the timer kept running with nothing left
 *  able to cancel it. */
interface ReaderState {
  file: FileSpanView;
  modelId: string;
  h: ReaderHandlers;
  /** The offset of the last window this reader asked for, kept after the
   *  answer lands. It says which end a waiting line belongs at, and it is what
   *  stops a render re-asking an offset that has already gone unanswered. */
  asked: number | null;
  /** Where the span started when the body was last drawn, or `null` before the
   *  first draw. A span that now starts lower has had text put in above what is
   *  on screen, and the scroll position has to move with it. */
  drawnLo: number | null;
  /** What the body drew last, as `bodySignature` states it, or `null` for a
   *  body nothing here put there. */
  drawn: string | null;
  idle: ReturnType<typeof setTimeout> | null;
}

const readers = new WeakMap<HTMLElement, ReaderState>();

/** Everything about a span that changes what the body looks like, in one
 *  string, so a render that would draw the same thing can leave it alone.
 *
 *  This runs on every frame the app receives — a resident streaming output
 *  while the operator reads a file re-renders this screen dozens of times a
 *  second — and the body is now a whole span rather than one window, one
 *  element per line of up to `MAX_LOADED_WINDOWS` windows. Rebuilding all of
 *  that under a finger is the jank the idle timer exists to keep away from a
 *  moving gesture; it must not arrive by another door.
 *
 *  Exact rather than approximate, and by value: a window's offset, the line it
 *  starts on, and either the length of its text or the room its spacer holds.
 *  Nothing else about a window can change without one of those changing —
 *  `admit` never rewrites the text at an offset that already has it, it only
 *  restores the text a spacer is waiting for. The waiting line is in it too,
 *  presence and end both, or a spinner would appear and move without a redraw.
 *
 *  Object identity would be cheaper and is deliberately not used: it says a
 *  span was rebuilt, not that it differs, and a transition that maps its
 *  windows and changes none of them would redraw the whole file.
 *
 *  `refusedTop`/`refusedBottom` are in it for the same reason `waiting` is: a
 *  render that draws the text but leaves the edge banner out is a render that
 *  thought it had nothing new to say, because nothing about the windows
 *  themselves changed the moment the server refused to extend them. */
function bodySignature(file: FileSpanView, waiting: 'above' | 'below' | null): string {
  // `total` is in the refusal term because the size is the only fact left about
  // a file that was refused, and it comes off every answer including this one —
  // a file being appended to earns `too_large` twice, and the first byte count
  // must not stay beside the second refusal.
  if (file.refused !== undefined) return `refused:${file.refused}/${file.total}`;
  // Nothing feeds the empty screen: it is one constant waiting line, drawn the
  // same whether or not a read is in flight, so the branch it is in is the
  // whole of its signature.
  if (file.windows.length === 0) return 'empty';
  const windows = file.windows.map((w) => (
    `${w.offset}/${w.first_line ?? ''}/${w.text === undefined ? `s${w.height ?? 0}` : `t${w.text.length}`}`
  ));
  return `${waiting ?? '-'}|${file.refusedTop ?? ''}|${file.refusedBottom ?? ''}|${windows.join(',')}`;
}

/** Which edge of the file the reader is approaching, or neither.
 *
 *  Zero height is not "at the bottom": a reader that has not been laid out has
 *  no bottom to approach, and every measurement is zero both before layout and
 *  under jsdom. Without this guard the arithmetic answers "near the top" and
 *  "near the bottom" at once, and the loader walks the whole file in a loop
 *  nothing terminates.
 *
 *  One viewport of slack at each end, so the next window is asked for while
 *  there is still something to read rather than at the moment the text runs
 *  out. */
const near = (s: HTMLElement): 'top' | 'bottom' | null => {
  if (s.clientHeight === 0) return null;
  if (s.scrollHeight - s.scrollTop - s.clientHeight <= s.clientHeight) return 'bottom';
  if (s.scrollTop <= s.clientHeight) return 'top';
  return null;
};

/** Which half of what is drawn the reader is in, and therefore which end of the
 *  span keeps its text when the rest is dropped. The middle of the viewport
 *  against the middle of the document: above it the reader is working upwards,
 *  below it downwards. */
const readerHalf = (s: HTMLElement): 'top' | 'bottom' =>
  (s.scrollTop + s.clientHeight / 2 < s.scrollHeight / 2 ? 'top' : 'bottom');

/** The evicted windows the reader can actually see.
 *
 *  `offsetTop` is read against the scroller, which is why `.reader-body` is
 *  `position:relative` in the stylesheet: without that the nearest positioned
 *  ancestor is the whole column and every offset is measured from the wrong
 *  origin.
 *
 *  The overlap is strict at both ends, so a scroller with no height sees
 *  nothing rather than seeing everything sitting at its origin — the same fact
 *  `near` guards, arriving here as arithmetic rather than as a second guard. */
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

/** What each drawn window measured, for the eviction about to run.
 *
 *  Read at the moment of stillness rather than at render time, so the numbers
 *  are the ones the layout settled on. Reported rather than written back onto
 *  the windows: what this screen is given is readonly all the way down, and a
 *  view editing the state it was handed is what that rule exists to stop. */
function measuredHeights(sc: HTMLElement): WindowHeight[] {
  const out: WindowHeight[] = [];
  for (const node of sc.querySelectorAll('[data-reader-window]')) {
    const e = node as HTMLElement;
    const offset = Number(e.getAttribute('data-reader-window'));
    if (Number.isFinite(offset) && e.offsetHeight > 0) out.push({ offset, height: e.offsetHeight });
  }
  return out;
}

/** Asks for one more piece of the file, if the reader wants one.
 *
 *  **A refill before an edge.** A hole under the reader's eyes is text they are
 *  looking at right now; an edge is text they are approaching. Where both have
 *  an answer the hole wins.
 *
 *  `gesture` says whether the operator moved, and it decides two things.
 *
 *  A render may *start* a load and may not *retry* one: without that, an ask
 *  that went unanswered is asked again on every heartbeat, because the state it
 *  failed from is the state the next render reads. A scroll is the operator
 *  asking again in person.
 *
 *  And a render may not start a *prepend*. Every span is drawn from its own
 *  first line, so a reader that has just been handed one is at the top of it by
 *  construction — "near the top" without a gesture is where every fresh reader
 *  begins and says nothing about where the operator wants to go. Reaching for
 *  the window above it anyway walks a rail jump backwards: the ball is placed
 *  at the top of the span, so the span growing upwards slides the ball away
 *  from where the finger just let it go. Downwards is not the same claim —
 *  a file whose text does not fill the screen it was opened on has reached its
 *  own end with nothing left to scroll, and no gesture is ever coming. A
 *  prepend already broken into pieces is finished either way, or the pieces sit
 *  in `prefix` waiting for a scroll that has no reason to happen. */
function maybeAsk(sc: HTMLElement, gesture: boolean): void {
  const st = readers.get(sc);
  if (!st) return;
  const file = st.file;
  // Nothing to extend. The first window of a file is asked for by whatever
  // opened it, and a jump whose answer never came leaves an empty span this
  // must not quietly answer with the top of the file.
  if (file.windows.length === 0 || file.refused !== undefined) return;
  // One window at a time: a second ask for the same file supersedes or queues,
  // and either way says nothing the first did not.
  if (file.loading === true) return;
  const edge = near(sc);
  const want = gesture || edge === 'bottom' || file.prefix.length > 0 ? edge : null;
  const off = nextRefill(file, visibleSpacerOffsets(sc)) ?? nextRequest(file, want);
  if (off === null || (!gesture && off === st.asked)) return;
  st.asked = off;
  st.h.onReadWindow(st.modelId, file.path, off);
}

/** Moves the ball to where the reader has scrolled to.
 *
 *  Called from the scroll listener and not left to the next render, because a
 *  scroll does not schedule one: `frameAffectsView` keeps heartbeats from
 *  redrawing, so between two windows arriving nothing else would put the ball
 *  where the operator now is. Skipped outright while a finger owns the ball —
 *  the gesture's own fraction is the truth for as long as it lasts, and the
 *  jump it ends in scrolls the reader itself.
 *
 *  `rails` is kept in step as well as the drawn ball, so a gesture starting
 *  from here starts from where the reader is. */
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

/** Cancels a pending eviction. A timer that outlived the file it was measuring
 *  would take text out of whatever is open by the time it fires. */
function stopReaderIdle(scope: Element | null): void {
  const sc = scope?.querySelector('[data-reader-scroll]') as HTMLElement | null;
  const st = sc ? readers.get(sc) : undefined;
  if (st?.idle != null) {
    clearTimeout(st.idle);
    st.idle = null;
  }
}

/** Draws the reader into its slot, reusing what is already there.
 *
 *  The rail and its bound gesture survive a re-render of the same file, for
 *  the reason the path field survives one: this runs on every frame the app
 *  receives, heartbeats included, and rebuilding the ball while a finger is on
 *  it drops the drag. The scroller survives for a second reason — it is what
 *  the operator's scroll position is stored on, and rebuilding it sends every
 *  open file back to its first line.
 */
function renderReader(
  slot: HTMLElement, view: { readonly modelId: string }, file: FileSpanView, h: ReaderHandlers,
): void {
  let reader = slot.firstElementChild as HTMLElement | null;
  if (!reader || reader.getAttribute('data-reader') !== file.path) {
    stopReaderIdle(reader);
    slot.replaceChildren();
    reader = el('div', { className: 'reader' });
    reader.setAttribute('data-reader', file.path);
    // The scroller and the thing that loads by scrolling are one element, and
    // the listener is bound once with it: the body's contents are rebuilt on
    // every answer, so a listener bound to anything inside would go with them.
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

  // The body is server state and holds nothing the operator is part-way
  // through, so it is rebuilt — except under a finger, where the waiting line
  // the gesture put there must not be replaced by the window it is leaving.
  const above = file.loading === true && state.asked !== null && state.asked < spanLo(file);
  const signature = bodySignature(file, file.loading === true ? (above ? 'above' : 'below') : null);
  // Redrawn when what it draws has changed, and not otherwise. Immediately when
  // it has: a window that arrived is text the operator is waiting for, and
  // holding it back until the reader is still would be a file that loads only
  // when nobody is looking.
  if (!dragging && signature !== state.drawn) {
    if (file.refused !== undefined) {
      body.replaceChildren(windowRefusal(file));
      state.drawnLo = null;
    // Nothing held: a file just tapped, or a jump whose answer has not landed.
    } else if (file.windows.length === 0) {
      body.replaceChildren(windowWaiting());
      state.drawnLo = null;
    // Every window the reader holds, in the order they sit in the file, with
    // the waiting line at the end that was asked for while another is in
    // flight. The line goes *beside* what is held rather than in place of it,
    // or asking for the next window would take away the text the operator is
    // still reading — and it goes at the end being fetched, or a reader
    // travelling upwards is told the file is loading downwards.
    } else {
      const lo = spanLo(file);
      const drawn = file.windows.map(windowText);
      if (file.loading === true) {
        if (above) drawn.unshift(windowWaiting());
        else drawn.push(windowWaiting());
      }
      // Placed after the waiting line rather than instead of it: the two never
      // point at the same edge, because a dead edge is exactly the edge
      // `nextRequest` refuses to ask at again, so nothing is ever in flight
      // there for `windowWaiting` to describe.
      if (file.refusedTop !== undefined) drawn.unshift(edgeRefusal(file.refusedTop));
      if (file.refusedBottom !== undefined) drawn.push(edgeRefusal(file.refusedBottom));
      // Text arriving above what is on screen pushes it down, and the scroller
      // keeps the `scrollTop` it had — so the line the operator was reading
      // moves out from under them by however much arrived. Correcting in the
      // same frame as the insert is what makes a prepend invisible. Re-entering
      // a span already drawn needs no correction: the spacer was holding that
      // room already, so nothing moves and the delta is zero.
      const grewAbove = above || (state.drawnLo !== null && lo < state.drawnLo);
      const heightBefore = body.scrollHeight;
      body.replaceChildren(...drawn);
      if (grewAbove) body.scrollTop += body.scrollHeight - heightBefore;
      state.drawnLo = lo;
    }
    state.drawn = signature;
  }

  // No rail for a file short enough to reach end to end by scrolling —
  // `RAIL_ABOVE_BYTES` says how short, and is the rail's thumb alone, not to
  // be reconciled with `scrubSpan`'s own ceiling. The `scrubSpan(file) > 0`
  // check stays even though `RAIL_ABOVE_BYTES` already exceeds
  // `WINDOW_TARGET_BYTES` and so implies it: a ball that cannot move is an
  // inert control on the one screen whose whole point is that it moves, and
  // that stays true on its own terms even if the two ceilings ever change
  // relative to each other.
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

  // Last, and after the body is in the document: a file that does not fill the
  // screen it was opened on has already reached its own bottom before anything
  // has been scrolled, and the reader that waits for a gesture that will never
  // come shows one window of a file the operator can see the end of.
  maybeAsk(body, false);
}

/** The reader, drawn into `slot` by a screen other than the explorer — the
 *  app screen's Source. The same reader, not a second one: the same span, the
 *  same loading by scrolling, the same rail and eviction, and the same reuse
 *  of what is already drawn across redraws. */
export function renderReaderInto(
  slot: HTMLElement, modelId: string, file: FileSpanView, h: ReaderHandlers,
): void {
  renderReader(slot, { modelId }, file, h);
}

/** Takes the reader out of `slot`, cancelling the eviction it may have
 *  pending — a timer that outlived the file it was measuring would report on
 *  whatever is open by the time it fires. */
export function clearReader(slot: HTMLElement): void {
  stopReaderIdle(slot);
  slot.replaceChildren();
}

const PATH_HINT = 'Return goes there. Escape puts the path back.';

/** The file explorer for one resident: where it is, what is in it, and a field
 *  to type somewhere else.
 *
 *  The reader — a window of one file's text, and the rail beside it — is the
 *  same screen with `view.file` set: the nav, the path field and the shell
 *  around them are one set of elements serving both, which is what keeps a
 *  half-typed path alive across opening a file and coming back out of it.
 */
export function renderFiles(
  root: HTMLElement, view: FilesView, h: FilesHandlers, now: number = Date.now(),
): void {
  // Reuse the shell rather than rebuilding it. `tunel-cp` sends a heartbeat
  // every few seconds and `app.ts` re-renders on every frame, so this function
  // runs constantly while the operator is standing still — and destroying a
  // focused input is what dismisses the keyboard on iOS, mid-word, losing
  // whatever had been typed. `renderBrowser` and `renderSession` both guard
  // their own inputs this way, for the same reason.
  //
  // A different session is a different screen: its root is a different
  // directory, and a half-typed path from the last one means nothing in it.
  let shell = root.firstElementChild as HTMLElement | null;
  const fresh = !shell
    || shell.getAttribute('data-files-shell') === null
    || shell.getAttribute('data-files-model') !== view.modelId;

  if (fresh) {
    root.replaceChildren();
    // A column locked to the viewport, as the session screen is: the reader's
    // text has to scroll inside a bounded box or the rail beside it grows to
    // the height of the file and takes the ball off the bottom of the screen.
    shell = el('div', { className: 'files-column' });
    shell.setAttribute('data-files-shell', '');
    shell.setAttribute('data-files-model', view.modelId);

    const nav = el('div', { className: 'filesnav' });
    // One back control for both screens, relabelled per render rather than
    // rebuilt: it sits in the shell the path field lives in, and rebuilding
    // the nav on the way into a file would take that field with it.
    const back = el('button', { className: 'back-btn' });
    back.setAttribute('data-files-back', '');
    nav.appendChild(back);
    const title = el('div', { className: 'filestitle' });
    title.setAttribute('data-files-title', '');
    nav.appendChild(title);
    shell.appendChild(nav);

    // Built once and never rebuilt — this is the input the comment above is
    // about. Everything that changes with the listing lives in a slot below.
    const field = el('div', { className: 'field pathfield' });
    const glyph = el('span', { className: 'pathglyph' });
    glyph.setAttribute('data-files-glyph', '');
    glyph.setAttribute('aria-hidden', 'true');
    field.appendChild(glyph);
    const input = el('input') as HTMLInputElement;
    input.setAttribute('data-files-path', '');
    input.setAttribute('aria-label', 'Path');
    // A path is not a sentence: the phone's own helpfulness turns `src/read.rs`
    // into `Src/read.rs` and offers corrections for every directory name.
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

  // The field's text follows the directory on screen, and is written **only
  // when that directory changes**. Two things would otherwise overwrite it on
  // the next heartbeat: a path being typed right now (the focus check), and a
  // path already committed and waiting for an answer — which is the frame where
  // a refusal is shown with the typed path still in the field, so it can be
  // corrected rather than retyped.
  // What the field shows is where the screen is standing, which while a file
  // is open is the file itself — that is the path the frame draws, and it is
  // the one worth having in the field when the operator edits it into a
  // sibling's name.
  const here = view.file !== undefined ? view.file.path : view.path;
  const shown = s.getAttribute('data-files-shown');
  if (document.activeElement !== input && shown !== here) input.value = here;
  s.setAttribute('data-files-shown', here);
  s.setAttribute('data-files-mode', view.file !== undefined ? 'reader' : 'listing');

  // `~` is the resident's own working directory. It sits outside the input
  // rather than inside its value, so nothing has to be stripped back off before
  // the path goes on the wire — what is typed is what is sent, and the server
  // resolves it against the root. Hidden while the operator is typing an
  // absolute path, which is a path stated in full and not relative to `~`.
  const refreshGlyph = () => {
    const absolute = input.value.startsWith('/');
    glyph.textContent = absolute ? '' : input.value === '' ? '~' : '~/';
  };

  // What the field says when there is nothing to correct: shown while it is
  // being edited, since it describes the two keys, and out of the way the rest
  // of the time. A refusal outranks it — that is the server's answer and it
  // stays until something replaces it.
  const refreshHint = () => {
    hintSlot.replaceChildren();
    if (view.error !== undefined) {
      const line = el('div', { className: 'hint is-halt' });
      line.setAttribute('data-files-error', '');
      line.setAttribute('role', 'status');
      // Red, so it carries the ×; a flex row so the × sits at its end.
      //
      // No nonce reaches this screen for a read, so each spell of an error
      // being on screen is its own attempt: numbered when it appears, and
      // forgotten the moment the error clears — which every new ask does. A
      // refusal put away stays away through redraws, and the same refusal
      // after asking again is a new line.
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

  // Re-pointed every render, by assignment rather than addEventListener: a
  // reused input must not keep a handler aimed at a directory the operator has
  // since navigated away from, nor accumulate one per render.
  let committing = false;
  const commit = () => {
    committing = true;
    h.onOpenPath(view.modelId, input.value.trim());
    // The keyboard comes down on go, as it does on the frame. The typed text
    // stays: `committing` is what keeps the blur below from restoring it, and
    // the render above leaves it alone until the path on screen actually
    // changes — so a refusal is read with the path that earned it still there.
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
  // Out of the reader is the folder the file is in; out of the listing is the
  // conversation. Both are the same control wearing the label of where it goes.
  const back = s.querySelector('[data-files-back]') as HTMLElement;
  const title = s.querySelector('[data-files-title]') as HTMLElement;
  if (view.file !== undefined) {
    const folder = parentOf(view.file.path) ?? '';
    back.textContent = '‹ Files';
    back.setAttribute('data-files-back', 'files');
    // The file's own name, which is what the operator is looking at. The path
    // above it says where it sits.
    title.textContent = view.file.path.slice(view.file.path.lastIndexOf('/') + 1);
    back.onclick = () => h.onListDir(view.modelId, folder);
  } else {
    back.textContent = '‹ Chat';
    back.setAttribute('data-files-back', 'chat');
    title.textContent = 'Files';
    back.onclick = () => h.onCloseFiles();
  }

  refreshGlyph();
  refreshHint();

  const noticeSlot = s.querySelector('.notice-slot') as HTMLElement;
  noticeSlot.replaceChildren();
  if (view.truncated !== undefined && view.truncated > 0) {
    // A count, not a flag: what the operator needs to know about a folder
    // showing part of itself is how much of it they are not looking at.
    const line = el('div', { className: 'browse-notice' },
      `${view.truncated} more ${view.truncated === 1 ? 'name is' : 'names are'} not shown — this folder is larger than one listing carries.`);
    line.setAttribute('data-files-truncated', '');
    line.setAttribute('role', 'status');
    noticeSlot.appendChild(line);
  }

  const entriesSlot = s.querySelector('.entries-slot') as HTMLElement;
  const readerSlot = s.querySelector('.reader-slot') as HTMLElement;

  if (view.file !== undefined) {
    // The listing is emptied rather than left standing: it is a screen's worth
    // of tappable rows that would otherwise still be reachable underneath the
    // file, and the stylesheet hides the slot either way.
    entriesSlot.replaceChildren();
    renderReader(readerSlot, view, view.file, h);
    return;
  }
  stopReaderIdle(readerSlot);
  readerSlot.replaceChildren();

  // Rebuilt every render, and deliberately: a listing is server state, holds
  // nothing the operator is part-way through, and a refusal must leave it
  // standing exactly as it was rather than replacing it with an error screen.
  entriesSlot.replaceChildren();
  const parent = parentOf(view.path);
  if (parent !== null) entriesSlot.appendChild(upRow(view, parent, h));
  for (const e of view.entries) entriesSlot.appendChild(entryRow(view, e, now, h));

  if (view.loading === true) {
    const wait = el('div', { className: 'browse-loading' }, 'Loading…');
    wait.setAttribute('role', 'status');
    entriesSlot.appendChild(wait);
  } else if (view.entries.length === 0 && view.error === undefined) {
    // Said out loud, because an empty listing and a screen that failed to draw
    // look identical when neither says anything.
    const none = el('div', { className: 'browse-loading' }, 'Nothing in this folder.');
    none.setAttribute('data-files-empty', '');
    entriesSlot.appendChild(none);
  }
}

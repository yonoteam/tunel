import type { ConnEvent } from '../conn.js';
import type { BrowseView } from '../views/types.js';
// The span's rules, shared with the reader that draws it rather than
// reimplemented here. The module is pure arithmetic over the run of windows —
// it touches no DOM — and it sits beside the view because that is what applies
// it on every scroll; one implementation is what keeps the state the model
// holds and the shape the reader draws from drifting apart.
import {
  admit, emptySpan, evict, markRefill, markRefused, spanHi, type Span, type WindowHeight,
} from '../views/reader-span.js';
// The server's own preview ceiling, mirrored. This module is where it is
// applied, because the size is known here — off the row that was tapped —
// before anything goes on the wire.
import { PREVIEW_MAX_BYTES } from '../views/reader-limits.js';
import type {
  AppScreenState, FileSpanState, FilesState, NavigationState, PreviewState, Transition,
} from './types.js';
import type { ActivityRow } from './types.js';
import { conversationChannel, directChildren, unidentifiedOwnerOf } from './workspaces.js';
import { readRefusalSentence } from './refusals.js';

/** The `listing` arm of `ConnEvent`, reused rather than redeclared so this
 *  module cannot drift from what the connection actually emits. */
export type ListingEvent = Extract<ConnEvent, { kind: 'listing' }>;
/** The explorer's three arms, reused for the same reason. */
export type FileListingEvent = Extract<ConnEvent, { kind: 'file-listing' }>;
export type FileWindowEvent = Extract<ConnEvent, { kind: 'file-window' }>;
export type ReadUnansweredEvent = Extract<ConnEvent, { kind: 'read-unanswered' }>;
export type ReadReleasedEvent = Extract<ConnEvent, { kind: 'read-queue-released' }>;

/** What the reader asks for on its own behalf: a window of the file it is
 *  already showing, at a byte offset. Raised by the view, not by the wire,
 *  which is why it is declared here rather than extracted from `ConnEvent`.
 *
 *  Carries no `kind`: the two events that arrive as one of these — `read-window`
 *  and `read-jump` — differ in which function below they reach, and a function
 *  that re-read the kind out of its own argument could disagree with the arm
 *  that called it. */
export interface ReadWindowAsk {
  readonly modelId: string;
  readonly path: string;
  readonly offset: number;
}

export const initialNavigation: NavigationState =
  {
    openModel: null,
    conversationPane: 'conversation', spawnedStack: [],
    browsing: null, files: null, found: null, preview: null,
    compactFor: null, modelPickerFor: null, settings: false,
  };

/** Opening a session leaves the picker, which is what makes this reachable
 *  from the folder browser: `browsing` clears here so `app.ts`'s render
 *  order — which draws the browser first while it is set — does not hide a
 *  session opened from there.
 *
 *  The subscribe is `from-zero`: the resident can emit trace frames before
 *  this subscription lands, and a live-only subscription would show only
 *  later frames — a session opened from a stopped state would never show
 *  its own history at all. */
export function openSession(s: NavigationState, id: string): Transition<NavigationState> {
  return {
    state: {
      ...s, openModel: id,
      conversationPane: 'conversation', spawnedStack: [],
      browsing: null, files: null, found: null, preview: null,
      compactFor: null, modelPickerFor: null, settings: false,
    },
    effects: [{ kind: 'subscribe', channel: `trace/${id}`, mode: 'from-zero' }],
  };
}

export function back(s: NavigationState): Transition<NavigationState> {
  // The found conversation sits over its owner's Spawned pane, like the
  // explorer over a conversation: closing it is a return.
  if (s.found !== null) return { state: { ...s, found: null }, effects: [] };
  if (s.openModel !== null && s.conversationPane === 'spawned') {
    return { state: { ...s, conversationPane: 'conversation' }, effects: [] };
  }
  if (s.openModel !== null && s.spawnedStack.length > 0) {
    const parentId = s.spawnedStack[s.spawnedStack.length - 1]!;
    return {
      state: {
        ...s, openModel: parentId, conversationPane: 'spawned',
        spawnedStack: s.spawnedStack.slice(0, -1),
        files: null, found: null, preview: null, compactFor: null, modelPickerFor: null,
      },
      effects: [{ kind: 'subscribe', channel: `native-unattributed/${parentId}`, mode: 'from-zero' }],
    };
  }
  return {
    state: {
      ...s, openModel: null,
      conversationPane: 'conversation', spawnedStack: [],
      files: null, found: null, preview: null,
      compactFor: null, modelPickerFor: null, settings: false,
    },
    effects: [],
  };
}

/** Opens the current resident's immediate-child/fallback pane. The durable
 *  native channel is subscribed independently from conversation traces; its
 *  records are never appended to the parent conversation. */
export function openSpawnedPane(s: NavigationState, ownerId: string): Transition<NavigationState> {
  if (s.openModel !== ownerId) return { state: s, effects: [] };
  return {
    state: {
      ...s, conversationPane: 'spawned', files: null, found: null, preview: null,
      compactFor: null, modelPickerFor: null,
    },
    effects: [{ kind: 'subscribe', channel: `native-unattributed/${ownerId}`, mode: 'from-zero' }],
  };
}

/** Opens exactly one immediate child conversation. Its own trace subscription
 *  is the only trace stream requested; the ancestry stack remembers which
 *  Spawned pane Conversation Back restores. */
export function openSpawnedChild(
  s: NavigationState, parentId: string, childId: string,
): Transition<NavigationState> {
  // The action can originate from the parent pane or from a typed spawn
  // outcome link in that same parent's conversation. Both return through the
  // parent's Spawned pane, which is why it always becomes the remembered
  // parent view on Back.
  if (s.openModel !== parentId) return { state: s, effects: [] };
  return {
    state: {
      ...s, openModel: childId, conversationPane: 'conversation',
      spawnedStack: [...s.spawnedStack, parentId],
      files: null, found: null, preview: null, compactFor: null, modelPickerFor: null,
    },
    effects: [{ kind: 'subscribe', channel: conversationChannel(childId), mode: 'from-zero' }],
  };
}

/** Opens the read-only conversation of a Claude Code process found running
 *  inside the open resident. Subscribes to nothing: the conversation is not a
 *  trace channel, and the screen asks for its own pages. */
export function openFound(
  s: NavigationState, ownerId: string, foundId: string,
): Transition<NavigationState> {
  if (s.openModel !== ownerId) return { state: s, effects: [] };
  return {
    state: {
      ...s, found: { ownerId, foundId }, files: null, preview: null,
      compactFor: null, modelPickerFor: null,
    },
    effects: [],
  };
}

/** Returns from the fallback/list pane to its resident conversation without
 *  changing the resident ancestry or root workspace breadcrumb. */
export function showConversationPane(s: NavigationState, ownerId: string): Transition<NavigationState> {
  if (s.openModel !== ownerId || s.conversationPane === 'conversation') return { state: s, effects: [] };
  return { state: { ...s, conversationPane: 'conversation' }, effects: [] };
}

/** Keeps only real parent links across an authoritative activity refresh.
 *  Unchanged state is returned by identity so the stable session shell does
 *  not rebuild. Fallback-owner ids come from the owner-scoped projection,
 *  never from a display label or a shared global id map. */
export function reconcileSpawnedNavigation(
  s: NavigationState,
  rows: readonly ActivityRow[],
  fallbackOwnerIds: ReadonlySet<string>,
): NavigationState {
  if (s.openModel === null) return s;
  const byId = new Map(rows.map((row) => [row.id, row]));
  // The unidentified row has no activity row of its own; its ancestry is the
  // owner it names, still in the projection.
  const unidentified = unidentifiedOwnerOf(s.openModel);
  if (unidentified !== undefined) {
    const parent = s.spawnedStack[s.spawnedStack.length - 1];
    if (parent === unidentified && byId.has(unidentified)) return s;
    return s.spawnedStack.length === 0 ? s : { ...s, spawnedStack: [] };
  }
  if (!byId.has(s.openModel)) {
    // A conversation already on screen remains readable if its row disappears
    // during a refresh. Only its impossible ancestry and pane are pruned.
    if (s.spawnedStack.length === 0 && s.conversationPane === 'conversation') return s;
    return { ...s, conversationPane: 'conversation', spawnedStack: [] };
  }
  const selectedOwner = byId.get(s.openModel)!;
  const corroboratedIndependent = selectedOwner.execution_kind === 'independent'
    && selectedOwner.execution_owner_id === selectedOwner.id
    && selectedOwner.authority_owner_id === selectedOwner.id;

  const ancestry: string[] = [];
  let expectedChild = s.openModel;
  for (let i = s.spawnedStack.length - 1; i >= 0; i -= 1) {
    const parentId = s.spawnedStack[i]!;
    const child = byId.get(expectedChild);
    if (!child || child.parent_id !== parentId || !byId.has(parentId)) break;
    ancestry.unshift(parentId);
    expectedChild = parentId;
  }
  const stack = ancestry;
  const pane = s.conversationPane === 'spawned'
    && directChildren(rows, s.openModel).length === 0
    && (selectedOwner.finished_children ?? 0) === 0
    && !fallbackOwnerIds.has(s.openModel) && !corroboratedIndependent
    ? 'conversation' : s.conversationPane;
  if (stack.length === s.spawnedStack.length && pane === s.conversationPane) return s;
  return { ...s, spawnedStack: stack, conversationPane: pane };
}

export function openBrowser(s: NavigationState): Transition<NavigationState> {
  return {
    state: {
      ...s, openModel: null,
      conversationPane: 'conversation', spawnedStack: [],
      browsing: { path: '', parent: null, entries: [] }, files: null, found: null, preview: null, settings: false,
      compactFor: null, modelPickerFor: null,
    },
    effects: [{ kind: 'send-browse', path: '' }],
  };
}

export function closeBrowser(s: NavigationState): Transition<NavigationState> {
  return { state: { ...s, browsing: null }, effects: [] };
}

/**
 * What a `listing` event turns into on the browse screen. Pure: no DOM, no
 * connection — so the shape this hands to the view (a real `sessions` count
 * and `modified` time per entry, the resolved `root`, `here_sessions`) can be
 * pinned down with a plain unit test rather than only discovered by using the
 * app. A shim that turned a real `sessions` count into a synthesized 0-or-1
 * lived at exactly this seam, unnoticed, because nothing exercised it
 * directly — `app.ts`'s own handler only ever passed a `ConnEvent` through to
 * a render call, which stayed green whether or not the numbers inside it were
 * real.
 *
 * A late listing cannot reopen a browser the user has closed: if `browsing`
 * is already null, the event is dropped and the state comes back unchanged.
 *
 * A fresh listing clears `notice` unconditionally: whatever the last launch
 * attempt from this screen said is not about the folder now being shown.
 *
 * A refusal is answered against the path that was *asked for*, not a place
 * the browse ever reached — the server never resolved a directory to
 * describe a `root` from, and `path` here just echoes the request back. So a
 * refusal does not replace the view: it keeps whatever the previous listing
 * established (`path`, `root`, `entries`, and the rest) and only lands the
 * new `error` on top. `browsing` is only ever non-null here because the guard
 * above already returned for the null case, so there is always something
 * established to fall back to by the time a refusal is handled.
 */
export function listing(s: NavigationState, e: ListingEvent): Transition<NavigationState> {
  if (!s.browsing) return { state: s, effects: [] };
  const prev: BrowseView = s.browsing;
  if (e.error !== undefined) {
    return { state: { ...s, browsing: { ...prev, error: e.error, notice: undefined } }, effects: [] };
  }
  return {
    state: {
      ...s,
      browsing: {
        path: e.path,
        parent: e.parent,
        entries: e.entries,
        root: e.root,
        here_sessions: e.here_sessions,
        error: e.error,
        notice: undefined,
      },
    },
    effects: [],
  };
}

/** Lands a launch notice on the browse screen, leaving everything else the
 *  last listing established — the mirror of `clearBrowseError` below, and the
 *  reason the composition point does not need to know what a `BrowseView`
 *  holds in order to say one sentence over it. A no-op when the browser is
 *  closed, for the same reason `listing` is. */
export function browseNotice(s: NavigationState, notice: string): Transition<NavigationState> {
  if (!s.browsing) return { state: s, effects: [] };
  return { state: { ...s, browsing: { ...s.browsing, notice } }, effects: [] };
}

/** Drops the error the browse screen is showing, leaving everything else the
 *  last listing established. Asking for a launch from that screen is what
 *  calls it: whatever the previous attempt could not do is not what this
 *  attempt is doing, and leaving it up would read as this one's answer. A
 *  no-op when the browser is closed, for the same reason `listing` is. */
export function clearBrowseError(s: NavigationState): Transition<NavigationState> {
  if (!s.browsing) return { state: s, effects: [] };
  return { state: { ...s, browsing: { ...s.browsing, error: undefined } }, effects: [] };
}

/** Listing-specific errors annotate the open browser; other transport errors
 *  remain list-level so they are not attributed to a directory. A no-op when
 *  the browser is already closed, for the same reason `listing` is. */
export function browseError(s: NavigationState): Transition<NavigationState> {
  if (!s.browsing) return { state: s, effects: [] };
  return {
    state: { ...s, browsing: { ...s.browsing, error: 'This folder could not be read.', notice: undefined } },
    effects: [],
  };
}

/* ---------------------------------------------------------------------------
 * The file explorer, inside one conversation.
 *
 * Three taps and a typed path collapse into one ask — `send-read` — and the
 * control plane decides what the answer is by resolving the path against the
 * filesystem. Nothing here guesses whether a path names a file: a row already
 * knows, and a typed path is nobody's to guess at. That is why `openPath`
 * below sends exactly one frame and leaves `file` alone until the answer says
 * which screen it is.
 *
 * Every ask clears `error` and every answer replaces it, so a refusal on
 * screen is always the answer to the last thing asked.
 * ------------------------------------------------------------------------- */

/** What the operator is told when a read produced nothing at all. Not the same
 *  sentence as a refusal: the server did not decline this, it never spoke. */
const NO_ANSWER = 'Nothing came back from that read. Ask for it again.';

/** What they are told when something came back that this build cannot read. */
const UNREADABLE_ANSWER = 'That answer could not be read.';

/** Opens the explorer over the conversation, at `path`.
 *
 *  `path` is decided by the caller and not here, because where the operator
 *  was last is in the store and the store is not something the model may
 *  reach. The session root is `''`, which is what a caller that has nothing
 *  remembered passes.
 *
 *  No entries and `loading` set, rather than an empty listing: an empty
 *  directory and a read still in flight are otherwise the same screen. */
export function openFiles(s: NavigationState, modelId: string, path: string): Transition<NavigationState> {
  return {
    state: { ...withoutOrphan(s), files: { modelId, path, entries: [], loading: true }, preview: null },
    effects: [{ kind: 'send-read', modelId, path }],
  };
}

/** Recheck a resolved message link through read. On refusal the same read
 *  route walks toward the root until a folder can be shown. */
export function openPathLink(s: NavigationState, modelId: string, path: string): Transition<NavigationState> {
  return {
    state: { ...withoutOrphan(s), files: { modelId, path: '', entries: [], loading: true, pathLink: { path } }, preview: null },
    effects: [{ kind: 'send-read', modelId, path }],
  };
}

function pathLinkRefused(s: NavigationState, path: string, error: string): Transition<NavigationState> | null {
  const files = s.files;
  if (!files?.pathLink || files.pathLink.path !== path) return null;
  const original = files.pathLink.error ?? error;
  if (path === '') {
    return { state: { ...s, files: { ...files, pathLink: undefined, error: original, loading: false } }, effects: [] };
  }
  const parent = path.slice(0, Math.max(0, path.lastIndexOf('/')));
  return {
    state: { ...s, files: { ...files, error: original, loading: true, pathLink: { path: parent, error: original } } },
    effects: [{ kind: 'send-read', modelId: files.modelId, path: parent }],
  };
}

/** Closes it, back to the conversation underneath. The directory is dropped
 *  for `closeBrowser`'s reason — a filesystem seen a while ago is a picture —
 *  and where it was standing is in the store, so reopening asks again from the
 *  same place rather than drawing a stale one. */
export function closeFiles(s: NavigationState): Transition<NavigationState> {
  return { state: { ...s, files: null, found: null, preview: null }, effects: [] };
}

/** Asks for a directory's names.
 *
 *  Leaves the reader immediately — that is what the back control at the top of
 *  an open file does — and keeps the listing already established underneath,
 *  so the folder appears at once and is refreshed when the answer lands. A
 *  cleared listing would blank the screen on every step into a subfolder, and
 *  on a refusal would leave nothing to have been refused *from*. */
export function listDir(s: NavigationState, modelId: string, path: string): Transition<NavigationState> {
  if (!s.files) return { state: s, effects: [] };
  const { file: _leaving, pathLink: _link, ...rest } = s.files;
  return {
    state: { ...withoutOrphan(s), files: { ...rest, loading: true, error: undefined } },
    effects: [{ kind: 'send-read', modelId, path }],
  };
}

/** What a reader is held in: the explorer (`FilesState`), or the app
 *  screen's Source (`AppSourceState`). The same three fields under the same
 *  names in both, so every transition below moves either one, and there is
 *  one set of reader rules rather than two. */
interface ReaderHost {
  readonly file?: FileSpanState;
  readonly loading?: boolean;
  readonly error?: string;
}

/** Which reader an event about `(modelId, path)` belongs to.
 *
 *  **The app's Source first, and only while it is open.** An event naming the
 *  file the app screen was opened on is Source's; with Source closed it is an
 *  answer nobody is waiting for any more and lands nowhere — above all not in
 *  the listing under the app, where a window would turn the folder Back
 *  returns to into the reader. Anything else is the explorer's, as it always
 *  was, when the explorer is open on that session. */
function readerRoute(s: NavigationState, modelId: string, path: string): 'source' | 'files' | null {
  const a = s.app;
  if (a && a.modelId === modelId && a.path === path) return a.source ? 'source' : null;
  if (isOrphan(s, modelId, path)) return null;
  return mine(s, modelId) ? 'files' : null;
}

/** Whether `(modelId, path)` is the read a closed Source left behind. */
function isOrphan(s: NavigationState, modelId: string, path: string): boolean {
  const o = s.orphanRead;
  return o !== undefined && o.modelId === modelId && o.path === path;
}

/** `s` without the orphaned Source read, because a newer ask has superseded
 *  it on the wire: `Conn.sendRead` holds one read at a time and drops a
 *  superseded one's answer, deadline and queued follow-up.
 *
 *  **Only a new ask clears it, never the answer it was waiting for.** A
 *  Source opened twice queues a second read one deep behind the first, and the
 *  first answer releases it: clearing on that answer would let the follow-up's
 *  release, window or silence through to the listing. Until the explorer asks
 *  for something, every event naming that pair is the orphan's. */
function withoutOrphan(s: NavigationState): NavigationState {
  if (s.orphanRead === undefined) return s;
  const { orphanRead: _o, ...rest } = s;
  return rest;
}

/** `s` with `f` applied to the reader `route` names. */
function inReader(
  s: NavigationState, route: 'source' | 'files', f: <T extends ReaderHost>(host: T) => T,
): NavigationState {
  if (route === 'source') return { ...s, app: { ...s.app!, source: f(s.app!.source!) } };
  return { ...s, files: f(s.files!) };
}

/** What is waiting, for a read that has gone out for `path`.
 *
 *  A window of the file already open marks the *file* loading: the reader
 *  keeps showing the span it has while the next window arrives, and the rail
 *  must not jump to the top of a file it is halfway down. A read for anything
 *  else marks the *listing* loading, since there is nothing in the reader yet
 *  to keep — the folder stays up until the answer turns the screen into the
 *  reader. */
function arming<T extends ReaderHost>(host: T, path: string): T {
  const here = host.file;
  return here && here.path === path
    ? { ...host, file: { ...here, loading: true }, error: undefined }
    : { ...host, loading: true, error: undefined };
}

/** Asks for a window of one file, from `offset` — a tap on a file row, or the
 *  top of a file a path named. The span already on screen is left standing;
 *  what becomes of it is decided by the answer, in `fileWindow`. */
export function readFile(
  s: NavigationState, modelId: string, path: string, offset: number,
): Transition<NavigationState> {
  if (!s.files) return { state: s, effects: [] };
  return {
    state: { ...withoutOrphan(s), files: arming({ ...s.files, pathLink: undefined }, path) },
    effects: [{ kind: 'send-read', modelId, path, offset }],
  };
}

/** Asks for the window that continues the span, in either direction.
 *
 *  The answer has to abut what is held or `admit` discards it, so this is only
 *  ever raised with an offset the span itself named — `nextRequest` in
 *  `views/reader-span.ts` is what computes one. A jump is the other event,
 *  below, and taking this one for a jump is exactly the mistake that leaves a
 *  reader that will not move. */
export function readWindow(s: NavigationState, e: ReadWindowAsk): Transition<NavigationState> {
  const route = readerRoute(s, e.modelId, e.path);
  if (!route) return { state: s, effects: [] };
  return {
    state: inReader(route === 'files' ? withoutOrphan(s) : s, route, (host) => arming(host, e.path)),
    effects: [{ kind: 'send-read-window', modelId: e.modelId, path: e.path, offset: e.offset }],
  };
}

/** Goes somewhere else in the file: the rail, carried and let go.
 *
 *  **The span is emptied here, at request time, and not when the answer
 *  arrives.** A window from the far side of a file does not touch what is
 *  held, so `admit` would discard it as a piece of no span — correctly — and
 *  the reader would sit on the text it already had while the ball pointed
 *  somewhere else. Emptying first gives the answer somewhere to land.
 *
 *  `path` and `total` survive, so the screen stays the reader for this file
 *  rather than blinking back to the folder while the jump is in flight. */
export function readJump(s: NavigationState, e: ReadWindowAsk): Transition<NavigationState> {
  const route = readerRoute(s, e.modelId, e.path);
  if (!route) return { state: s, effects: [] };
  const cleared = <T extends ReaderHost>(host: T): T => {
    const here = host.file;
    return here
      ? {
        ...host,
        file: {
          ...here, windows: [], prefix: [],
          deadTop: false, deadBottom: false, refusedTop: undefined, refusedBottom: undefined,
        },
      }
      : host;
  };
  return {
    state: inReader(route === 'files' ? withoutOrphan(s) : s, route, (host) => arming(cleared(host), e.path)),
    effects: [{ kind: 'send-read-window', modelId: e.modelId, path: e.path, offset: e.offset }],
  };
}

/** A read that had queued behind another for the same file has just gone out.
 *
 *  Nothing is sent from here — the frame is already on the wire — and the
 *  whole of what this does is put the waiting back. The answer that released
 *  the queue has just cleared `loading`, and a queue release is the one
 *  dispatch that does not run through an effect of its own, so without this
 *  the window now outstanding is one nothing on screen says was asked for. */
export function readReleased(s: NavigationState, e: ReadReleasedEvent): Transition<NavigationState> {
  const route = readerRoute(s, e.modelId, e.path);
  if (!route) return { state: s, effects: [] };
  return { state: inReader(s, route, (host) => arming(host, e.path)), effects: [] };
}

/** What the reader reports once it has stopped moving.
 *
 *  `keepNear` is the end of the span the operator is at; `heights` is what each
 *  drawn window measured, which is a fact only a laid-out screen has. Both
 *  travel in the ask rather than being written onto the span by the view: every
 *  field of a window is readonly precisely so that the screen drawing one
 *  cannot edit it. */
export interface ReaderIdleAsk {
  readonly modelId: string;
  readonly path: string;
  readonly keepNear: 'top' | 'bottom';
  readonly heights: readonly WindowHeight[];
}

/** Takes text away from the windows furthest from where the operator is
 *  reading, and records what the rest measured so the gaps hold their room.
 *
 *  **The one caller of `evict`, and it is raised only from stillness.** An
 *  answer landing must never evict: dropping a window moves everything below
 *  it, the correction is a write to `scrollTop`, and a write to `scrollTop`
 *  during an iOS momentum scroll stops the gesture under the finger. It is also
 *  the wrong moment arithmetically — mid-scroll there is no settled layout to
 *  measure, so the spacers left behind would hold guesses.
 *
 *  A report about a file the explorer has moved on from is dropped, for the
 *  reason every answer here is: the timer that raised it was armed on a screen
 *  the operator may already have left. */
export function readerIdle(s: NavigationState, e: ReaderIdleAsk): Transition<NavigationState> {
  const route = readerRoute(s, e.modelId, e.path);
  const prev: ReaderHost | null | undefined = route === 'source' ? s.app?.source
    : route === 'files' ? s.files : null;
  const here = prev?.file;
  if (!route || !here || here.path !== e.path) return { state: s, effects: [] };

  const measured = new Map(e.heights.map((m) => [m.offset, m.height]));
  const windows = here.windows.map((w) => {
    const px = measured.get(w.offset);
    return px !== undefined && px !== w.height ? { ...w, height: px } : w;
  });
  const remeasured: Span = windows.every((w, i) => w === here.windows[i])
    ? here
    : { ...here, windows };
  const next = evict(remeasured, e.keepNear);
  if (next === here) return { state: s, effects: [] };
  return { state: inReader(s, route, (host) => ({ ...host, file: { ...here, ...next } })), effects: [] };
}

/** Goes to a path the operator typed, whose kind nothing here knows.
 *
 *  **One ask, with no offset.** The control plane resolves the path and answers
 *  with a listing or with the top of a file, and which of the two it was is
 *  read off the answer below. Nothing probes and nothing retries — an earlier
 *  contract asked for a listing and re-asked on the error it came back with,
 *  which cost two round trips and put a refusal on screen for the most ordinary
 *  thing a person does with a path field.
 *
 *  `file` is deliberately left standing. Clearing it would drop out of the
 *  reader and back into it for a path naming a sibling file, which is the
 *  commonest thing this field is used for. */
export function openPath(s: NavigationState, modelId: string, path: string): Transition<NavigationState> {
  if (!s.files) return { state: s, effects: [] };
  return {
    state: { ...withoutOrphan(s), files: { ...s.files, pathLink: undefined, loading: true, error: undefined } },
    effects: [{ kind: 'send-read', modelId, path }],
  };
}

/** Whether an answer belongs to the explorer that is open.
 *
 *  A late answer cannot reopen an explorer the operator has closed, and one
 *  about a different session cannot land on this one — the control channel is
 *  per device, not per screen, and a read outstanding when they left a session
 *  is answered after they have opened another. */
function mine(s: NavigationState, modelId: string): FilesState | null {
  return s.files && s.files.modelId === modelId ? s.files : null;
}

/** A directory the server listed, or refused.
 *
 *  A refusal keeps everything the last listing established and lands only the
 *  sentence, exactly as `listing` does on the browse screen: the server never
 *  resolved a directory to describe, so `path` here is the request echoed back
 *  and replacing the view with it would move the operator somewhere that does
 *  not exist.
 *
 *  A listing that *was* served clears `file`, because a listing is the answer
 *  to a question about a directory and the screen for one is not the reader.
 *  It also asks for the location to be written down — on the answer and never
 *  on the tap, so a path that was refused is not somewhere the explorer
 *  reopens onto. */
export function fileListing(s: NavigationState, e: FileListingEvent): Transition<NavigationState> {
  const prev = mine(s, e.modelId);
  if (!prev) return { state: s, effects: [] };
  if (e.error !== undefined) {
    const fallback = pathLinkRefused(s, e.path, e.error);
    if (fallback) return fallback;
    return { state: { ...s, files: { ...prev, error: e.error, loading: false } }, effects: [] };
  }
  return {
    state: {
      ...s,
      files: {
        modelId: prev.modelId,
        path: e.path,
        entries: e.entries,
        truncated: e.truncated,
        error: prev.pathLink?.error,
        loading: false,
      },
    },
    effects: [{ kind: 'save-explorer-location', modelId: e.modelId, path: e.path }],
  };
}

/** A window of one file, or a file the server would not read.
 *
 *  A window that continues the span is admitted into it; one that belongs to
 *  another file starts a fresh span. What decides which is the path the answer
 *  names, never the offset it carries — the reader can hold a span from the
 *  middle of a file, and a sequence number is not what says a window is new.
 *
 *  **A refusal means two different things and is recorded in two places.**
 *  With nothing on screen it is about the file itself — `not_text` and
 *  `too_large` are facts about what the operator tapped — and the reader is
 *  the screen that says them, with the file's size, which on a refusal is the
 *  only thing left known about it. With a span already held it is the answer
 *  to a request at one edge of that span, and the text stays: the edge is
 *  marked dead, with the word that killed it, so the reader stops asking a
 *  file that ends where it said it does and the screen has something to tell
 *  the operator about that edge — replacing a readable span with a refusal
 *  sentence would take away what the operator was reading.
 *
 *  A refusal is not written down as a location either way, since reopening
 *  onto a file that cannot be read would greet the operator with the refusal
 *  and nothing else. */
export function fileWindow(s: NavigationState, e: FileWindowEvent): Transition<NavigationState> {
  const route = readerRoute(s, e.modelId, e.path);
  if (!route) return { state: s, effects: [] };
  if (route === 'files' && s.files?.pathLink?.error !== undefined) {
    // A parent can itself have been replaced by a regular file. Keep walking:
    // the fallback promises a folder, not another file's contents.
    const fallback = pathLinkRefused(s, e.path, s.files.pathLink.error);
    if (fallback) return fallback;
  }
  if (route === 'files' && e.refused !== undefined) {
    const fallback = pathLinkRefused(s, e.path, readRefusalSentence(e.refused));
    if (fallback) return fallback;
  }
  return {
    state: inReader(s, route, (host) => ({ ...landed(host, e), ...(route === 'files' ? { pathLink: undefined } : {}) })),
    // Only the explorer remembers where it was: Source is a view of the app's
    // own file, and reopening the explorer onto it would open the reader on a
    // page the operator tapped to run.
    effects: e.refused === undefined && route === 'files'
      ? [{ kind: 'save-explorer-location', modelId: e.modelId, path: e.path }]
      : [],
  };
}

/** `host` with the window `e` landed in its span — `fileWindow`'s rules. */
function landed<T extends ReaderHost>(host: T, e: FileWindowEvent): T {
  const here = host.file;
  // `total` comes off every answer, including a refusal's: it is the file's
  // size as of this read, and a file being appended to is the ordinary case.
  const held: Span = here && here.path === e.path
    ? { ...here, total: e.total }
    : emptySpan(e.modelId, e.path, e.total);
  // Which of the three things a refusal is about is decided by what the
  // offset names, not by where it sits relative to the span: a refill asks for
  // a spacer *inside* the span, so comparing against `spanHi` alone files it
  // against the top edge wherever the hole really is.
  const spacer = held.windows.some((w) => w.offset === e.offset && w.text === undefined);
  const span = e.refused !== undefined
    ? (held.windows.length === 0
      ? held
      : spacer
        ? markRefill(held, e.offset, e.refused)
        : markRefused(held, e.offset >= spanHi(held) ? 'bottom' : 'top', e.refused))
    : admit(held, {
      offset: e.offset, length: e.length, text: e.text,
      ...(e.first_line !== undefined ? { first_line: e.first_line } : {}),
    });
  return {
    ...host,
    file: {
      ...span,
      // Only a refusal with nothing to show is the screen; an edge that
      // has run out is inside the span above.
      refused: span.windows.length === 0 ? e.refused : undefined,
      loading: false,
    },
    error: undefined,
    loading: false,
  };
}

/** A read that was never answered.
 *
 *  Said out loud rather than left as a spinner. Both `loading` flags are
 *  cleared, not one: a scrub that goes unanswered leaves the *file* waiting,
 *  and a tap on a row leaves the listing waiting, and the deadline does not
 *  know which of the two it is answering for. */
export function readUnanswered(s: NavigationState, e: ReadUnansweredEvent): Transition<NavigationState> {
  const route = readerRoute(s, e.modelId, e.path);
  if (!route) return { state: s, effects: [] };
  return { state: inReader(s, route, (host) => settled(host, NO_ANSWER)), effects: [] };
}

/** An answer that arrived in a shape this build cannot read. A different
 *  outcome from silence and given a different sentence, because "nothing came
 *  back" invites asking again and this does not. */
export function filesError(s: NavigationState): Transition<NavigationState> {
  // The event names no file. With Source open the read in flight is Source's:
  // the connection holds one read at a time, and Source's superseded any
  // other.
  // With a closed Source's read still out, the answer that would not parse is
  // that read's — no explorer ask has superseded it — and nobody's to show.
  if (!s.app?.source && s.orphanRead !== undefined) return { state: s, effects: [] };
  const route = s.app?.source ? 'source' : s.files ? 'files' : null;
  if (!route) return { state: s, effects: [] };
  return { state: inReader(s, route, (host) => settled(host, UNREADABLE_ANSWER)), effects: [] };
}

/** Nothing is in flight any more, and this is why. */
function settled<T extends ReaderHost>(host: T, error: string): T {
  return {
    ...host,
    error,
    loading: false,
    ...(host.file ? { file: { ...host.file, loading: false } } : {}),
  };
}

/* ---------------------------------------------------------------------------
 * The preview: one file shown as the document it is.
 *
 * Opened from a row that already knows what it is — the explorer routes a
 * PDF here instead of into the reader — and closed back onto the
 * listing it was opened from, which is still loaded underneath.
 *
 * Two outcomes and no third. The answer says where the document can be
 * fetched; the silence says nothing at all, because there is no refusal shape
 * for a preview on the wire. The one refusal that does exist is taken here,
 * before anything is sent, and only because the size is already known.
 * ------------------------------------------------------------------------- */

/** Asks for a preview of one file, or refuses it on the size the row carried.
 *
 *  **The ceiling is checked here rather than at the server's leisure.** A file
 *  over `PREVIEW_MAX_BYTES` is refused by the opener, and that refusal reaches
 *  the phone as nothing whatever — the wire cannot say it — so asking would
 *  spend a round trip to arrive at a ten-second deadline whose sentence could
 *  not name the size. Refused here, the operator is told how big the file is
 *  and what to do instead, immediately.
 *
 *  `total` is the size the listing gave, carried into the state so the screen
 *  can say it before any answer arrives and so a refusal has a number. */
export function openPreview(
  s: NavigationState, modelId: string, path: string, total: number,
): Transition<NavigationState> {
  if (total > PREVIEW_MAX_BYTES) {
    return {
      state: { ...s, preview: { modelId, path, total, refused: 'too_large' } },
      effects: [],
    };
  }
  return {
    state: { ...s, preview: { modelId, path, total } },
    effects: [{ kind: 'send-preview', modelId, path }],
  };
}

/** Back to the listing underneath. The explorer is left exactly as it was:
 *  the folder is still loaded, so returning to it costs nothing. */
export function closePreview(s: NavigationState): Transition<NavigationState> {
  return { state: { ...s, preview: null }, effects: [] };
}

/** Whether an answer belongs to the preview that is open — `mine`'s reasoning
 *  one screen up. The control channel is per device, not per screen, and an
 *  answer outstanding when the operator closed the screen must not reopen it.
 *
 *  Matched on the session and not on the path: `Conn` holds one outstanding
 *  preview and supersedes it, and the answer it emits carries the model id it
 *  asked under rather than the one the frame named. */
function minePreview(s: NavigationState, modelId: string): PreviewState | null {
  return s.preview && s.preview.modelId === modelId ? s.preview : null;
}

/** Where the document can be fetched, and what it turned out to be.
 *
 *  `kind` is the server's word and replaces nothing this end guessed: the
 *  explorer routed the tap by the name's extension, which decides which screen
 *  opens, and the server decided from the file's first bytes that it is a PDF.
 *  A file that is not one gets no answer at all, and the deadline speaks. */
export function previewReady(
  s: NavigationState, e: Extract<ConnEvent, { kind: 'preview-ready' }>,
): Transition<NavigationState> {
  const prev = minePreview(s, e.modelId);
  if (!prev) return { state: s, effects: [] };
  return {
    state: {
      ...s,
      preview: {
        ...prev, token: e.token, kind: e.previewKind, unanswered: undefined,
      },
    },
    effects: [],
  };
}

/** Nothing came back.
 *
 *  The whole of what four distinct server-side failures produce — no preview
 *  socket configured, no free worker on the control plane, a path the opener
 *  will not serve, a descriptor handoff that failed — because none of them has
 *  a frame to arrive in. It is recorded as an outcome rather than left as a
 *  screen still saying it is opening: the deadline firing is the only thing
 *  that separates any of those from waiting forever. */
export function previewUnanswered(
  s: NavigationState, e: Extract<ConnEvent, { kind: 'preview-unanswered' }>,
): Transition<NavigationState> {
  const prev = minePreview(s, e.modelId);
  if (!prev) return { state: s, effects: [] };
  return { state: { ...s, preview: { ...prev, unanswered: true } }, effects: [] };
}


/* ---------------------------------------------------------------------------
 * The app screen: one folder of a resident's, opened as an app and framed on
 * its own origin.
 *
 * Opened from the explorer (a folder holding `tunel-app.toml`, or a page row)
 * and closed back onto the screen it was opened from, which stays loaded
 * underneath. Every send — the tap, and the automatic reopens on a return to
 * the page or a reconnect — records its nonce, and an answer is matched
 * against that nonce alone.
 * ------------------------------------------------------------------------- */

export type AppReadyEvent = Extract<ConnEvent, { kind: 'app-ready' }>;
export type AppRefusedEvent = Extract<ConnEvent, { kind: 'app-refused' }>;
export type AppBoundaryEvent = Extract<ConnEvent, { kind: 'app-refused-boundary' }>;
export type AppUnansweredEvent = Extract<ConnEvent, { kind: 'app-unanswered' }>;

/** Opens a folder as an app on a fresh screen.
 *
 *  `screen` is the new screen's id, 128 random bits in hex, minted by the
 *  caller because this tree may not touch `crypto`. A new open from the
 *  explorer is always a new screen, so a late `close_app` for an earlier one
 *  cannot stop this app. `openNonce` is empty until the shell records the
 *  send's nonce (`appOpenSent`). */
export function openApp(
  s: NavigationState, modelId: string, path: string, screen: string,
): Transition<NavigationState> {
  const app: AppScreenState = {
    modelId, path, screen, openNonce: '', generation: 0,
    returnTo: s.preview ? 'preview' : 'files',
  };
  return { state: { ...s, app }, effects: [{ kind: 'send-open-app', modelId, path, screen }] };
}

/** Asks again for the app on screen, keeping its screen id: a return to the
 *  page, or the link coming back. What was showing stays until the answer
 *  says otherwise — `started` decides whether the frame reloads — but an
 *  earlier refusal or silence is cleared, since this ask may well succeed. */
export function reopenApp(s: NavigationState): Transition<NavigationState> {
  const a = s.app;
  if (!a) return { state: s, effects: [] };
  const { refused: _r, boundary: _b, unanswered: _u, ...rest } = a;
  return {
    state: { ...s, app: rest },
    effects: [{ kind: 'send-open-app', modelId: a.modelId, path: a.path, screen: a.screen }],
  };
}

/** Records the nonce a send went out under, for the screen it was sent for.
 *  A screen closed or replaced in the meantime is left alone. */
export function appOpenSent(s: NavigationState, screen: string, nonce: string): NavigationState {
  if (!s.app || s.app.screen !== screen) return s;
  return { ...s, app: { ...s.app, openNonce: nonce } };
}

/** The app screen whose newest open an answer names, or null. */
function mineApp(s: NavigationState, nonce: string): AppScreenState | null {
  return s.app && s.app.openNonce !== '' && s.app.openNonce === nonce ? s.app : null;
}

/** The app is ready at `origin`. `started: true` moves `generation`, which
 *  is what reloads the frame; `false` means the process was already running
 *  and whatever the frame holds is still good. */
export function appReady(s: NavigationState, e: AppReadyEvent): Transition<NavigationState> {
  const a = mineApp(s, e.nonce);
  if (!a) return { state: s, effects: [] };
  const { refused: _r, boundary: _b, unanswered: _u, ...rest } = a;
  return {
    state: {
      ...s,
      app: {
        ...rest, name: e.name, origin: e.origin,
        generation: e.started ? a.generation + 1 : a.generation,
      },
    },
    effects: [],
  };
}

/** The app did not open. `superseded` changes nothing: it says a newer open
 *  replaced this one, and the screen is already waiting on that. */
export function appRefused(s: NavigationState, e: AppRefusedEvent): Transition<NavigationState> {
  const a = mineApp(s, e.nonce);
  if (!a || e.reason === 'superseded') return { state: s, effects: [] };
  const { boundary: _b, unanswered: _u, ...rest } = a;
  return {
    state: {
      ...s,
      app: { ...rest, refused: { reason: e.reason, ...(e.detail !== undefined ? { detail: e.detail } : {}) } },
    },
    effects: [],
  };
}

/** The boundary turned the open away; nothing else is coming for it. */
export function appBoundaryRefused(s: NavigationState, e: AppBoundaryEvent): Transition<NavigationState> {
  const a = mineApp(s, e.nonce);
  if (!a) return { state: s, effects: [] };
  const { refused: _r, unanswered: _u, ...rest } = a;
  return { state: { ...s, app: { ...rest, boundary: e.reason } }, effects: [] };
}

/** Nothing came back inside the connection's deadline. */
export function appUnanswered(s: NavigationState, e: AppUnansweredEvent): Transition<NavigationState> {
  const a = mineApp(s, e.nonce);
  if (!a) return { state: s, effects: [] };
  const { refused: _r, boundary: _b, ...rest } = a;
  return { state: { ...s, app: { ...rest, unanswered: true } }, effects: [] };
}

/** Source: the tapped file's text, in the reader, over the app — which stays
 *  where it is, framed and running, so Back from Source finds whatever the
 *  operator was doing in it. One ordinary read of the top of the file; every
 *  answer, refill and silence after it lands in `app.source` (`readerRoute`),
 *  never in the listing underneath. Asked afresh each time it opens. */
export function openAppSource(s: NavigationState): Transition<NavigationState> {
  const a = s.app;
  if (!a || a.source) return { state: s, effects: [] };
  return {
    // Its own read takes over from any read a previous Source left behind:
    // the same file, so whatever answers lands here.
    state: { ...withoutOrphan(s), app: { ...a, source: { loading: true } } },
    effects: [{ kind: 'send-read', modelId: a.modelId, path: a.path, offset: 0 }],
  };
}

/** Back from Source, to the app. Nothing is sent: the app was never left. A
 *  window still on its way is dropped when it lands (`readerRoute`). */
export function closeAppSource(s: NavigationState): Transition<NavigationState> {
  const a = s.app;
  if (!a || !a.source) return { state: s, effects: [] };
  const { source: _source, ...rest } = a;
  return { state: { ...orphaning(s, a), app: rest }, effects: [] };
}

/** `s` marking `a`'s Source read as orphaned, if it may still be out — Source
 *  was waiting on the first window or on another one. */
function orphaning(s: NavigationState, a: AppScreenState): NavigationState {
  const src = a.source;
  const out = src !== undefined && (src.loading === true || src.file?.loading === true);
  return out ? { ...s, orphanRead: { modelId: a.modelId, path: a.path } } : s;
}

/** Back: leaves the app screen for the one it was opened from, and tells
 *  `tunel-cp` this screen is gone, which cancels an open still in flight and
 *  stops the app. */
export function closeApp(s: NavigationState): Transition<NavigationState> {
  const a = s.app;
  if (!a) return { state: s, effects: [] };
  const { app: _app, ...rest } = orphaning(s, a);
  return {
    state: rest,
    effects: [{ kind: 'send-close-app', modelId: a.modelId, path: a.path, screen: a.screen }],
  };
}

/** Opens the context sheet over a conversation, and closes it.
 *
 *  Leaving the session closes it too (see `back` and `openSession`): a sheet
 *  restored over a different conversation would be asking about a session the
 *  operator is no longer looking at. */
export function openCompact(s: NavigationState, id: string): Transition<NavigationState> {
  return { state: { ...s, compactFor: id }, effects: [] };
}

export function closeCompact(s: NavigationState): Transition<NavigationState> {
  return { state: { ...s, compactFor: null }, effects: [] };
}


/** Opens the model sheet over a conversation, and closes it.
 *
 *  `openCompact`'s shape and its reasons, including that leaving the session
 *  closes it (see `back` and `openSession`). The two sheets are not made
 *  mutually exclusive here: each is opened by its own control in the same bar,
 *  and a rule that closed one when the other opened would be state this file
 *  invents rather than state the operator asked for. The session view draws
 *  whichever is set, and nothing can set both without two taps. */
export function openModelPicker(s: NavigationState, id: string): Transition<NavigationState> {
  return { state: { ...s, modelPickerFor: id }, effects: [] };
}

export function closeModelPicker(s: NavigationState): Transition<NavigationState> {
  return { state: { ...s, modelPickerFor: null }, effects: [] };
}


/** Opens the settings screen over the list, and closes it.
 *
 *  Every other opener clears it (see `openSession`, `openBrowser` and `back`),
 *  so two screens can never both believe they own the root — the render order
 *  in `app.ts` would silently pick one and the other's state would sit there
 *  invisible. */
export function openSettings(s: NavigationState): Transition<NavigationState> {
  return {
    state: {
      ...s, openModel: null,
      conversationPane: 'conversation', spawnedStack: [],
      browsing: null, files: null, found: null, preview: null, settings: true,
      compactFor: null, modelPickerFor: null,
    },
    effects: [],
  };
}

export function closeSettings(s: NavigationState): Transition<NavigationState> {
  return { state: { ...s, settings: false }, effects: [] };
}

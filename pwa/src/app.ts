import { assertCrypto, CryptoUnsupportedError } from './env.js';
import { loadOrCreateDeviceKeys, hex } from './identity.js';
import {
  loadPairedState, savePairedState, parseBundle, loadDisplayPrefs, saveDisplayPrefs, DEFAULT_DISPLAY_PREFS,
  type DisplayPrefs, type PairedState,
  loadExplorerLocation, saveExplorerLocation, forgetExplorerLocation,
  loadDeployKey, saveDeployKey, markDeployKey, forgetDeployKey,
} from './store.js';
import { generateDeployKey, wrapDeployKey, deployFingerprint, deployFingerprintOfHex } from './deploy-identity.js';
import { TraceCache } from './cache.js';
import { Conn, type Transport, type ConnEvent } from './conn.js';
import { renderSettings } from './views/settings.js';
import { versionLabel } from './model/version.js';
import { renderPairing } from './views/pairing.js';
import { renameAsked } from './model/devices.js';
import { renderSession } from './views/session.js';
import { renderBrowser } from './views/browse.js';
import { renderWorkspaces } from './views/workspaces.js';
import { opensAsApp, renderFiles } from './views/files.js';
import { renderPreview } from './views/preview.js';
import { renderAppFrame } from './views/app-frame.js';
import { FoundFollow, renderFoundConversation } from './views/found-conversation.js';
import type { WindowHeight } from './views/reader-span.js';
import type {
  ApprovalDecision, Harness, LaunchOn, LaunchRow, ListView,
} from './views/types.js';
import { renderDeployStatus, type DeployOverlayView } from './views/deploy.js';
import type { RootOverlayView } from './views/root-card.js';
import {
  rootApproving, rootSent, rootPinFailed, rootDeclining, rootSendFailed, rootResultDrawn, rootResultExpired, rootResultDismissed, ROOT_DONE_KEEP,
  rootCardExpired, rootNoKey,
  type RootCommand,
} from './model/root.js';
import { frameAffectsView } from './wire.js';
import { coalesceRerender } from './render-schedule.js';
import { isLive } from './state.js';
import { initialState, apply, type AppEvent } from './model/app-model.js';
import {
  conversationChannel, descendants, groupWorkspaces, nativeControls, unidentifiedOwnerOf,
} from './model/workspaces.js';
import { projectSession } from './model/session-projection.js';
import { PathMessageCache, nextCandidates, pathRequestAllowed, performPathEffect } from './model/path-links.js';
import {
  closeBrowser, clearBrowseError, openFiles, closeFiles, listDir, readFile, openPath, openPathLink, readerIdle,
  openCompact, closeCompact, openModelPicker, closeModelPicker,
  openPreview, closePreview,
  openApp, reopenApp, closeApp, openAppSource, closeAppSource,
} from './model/navigation.js';
import { expandGap } from './model/trace.js';
import { send as sendChat, recordSent, notSent, draftChanged } from './model/chat.js';
import { requestStop, requestResume } from './model/lifecycle.js';
import { send as sendApproval } from './model/approvals.js';
import { toggleEdit } from './model/removal.js';
import {
  enterBulkSelection, leaveBulkSelection, toggleBulkSelection, selectAllBulkSelection,
  confirmBulkSelection, cancelBulkConfirmation, deepestFirst,
  isBulkRemovalEligible,
} from './model/bulk-removal.js';
import {
  beginTreeRemoval, cancelTreeRemoval, prepareTreeRemovalSend,
} from './model/tree-removal.js';
import { predictLaunchName, registeredNames } from './model/default-name.js';
import type { BulkRemovalScope } from './model/bulk-removal.js';
import { setNotify, pushResult } from './model/alerts.js';
import {
  approving, approved, pinFailed,
  installedExpired, deployCardExpired, installedDrawn, visibleResult, deployKeyRestored, deployKeyDone,
  initialCommitWatch, commitConnected, commitSaw, moveToCandidate, type CommitStep, type CandidateEnv,
} from './model/deploy.js';
import type { AppState, Effect } from './model/types.js';
import { DictationController } from './dictation.js';
import { rowsUnion } from './model/finished.js';

// Substituted at build time with the same name the service worker gives its
// shell cache — derived from the bytes of every asset shipped, so it moves
// whenever any of them does. Declared rather than imported: the value has to be
// baked into these bytes to identify them.
declare const __BUILD_ID__: string;
declare const __APP_VERSION__: string;
declare const __APP_RELEASED__: boolean;

/** The `/ws` address of the origin this page was loaded from. A code pairing
 *  has no printed bundle to name one, and the app ships under
 *  `connect-src 'self'`, so this origin is the only one it could dial. */
function wsUrlHere(): string {
  return `${location.protocol === 'http:' ? 'ws:' : 'wss:'}//${location.host}/ws`;
}

/** The server's Noise key, from the origin this page already trusts. A 404 is
 *  a server older than the route, which pairs only by pasted text. */
async function fetchServerKey(): Promise<string | 'old-server'> {
  const res = await fetch('/server-key', { cache: 'no-store' });
  if (res.status === 404) return 'old-server';
  if (!res.ok) throw new Error(`server key: HTTP ${res.status}`);
  const body = await res.json() as { server_pub_hex?: unknown };
  const key = body.server_pub_hex;
  if (typeof key !== 'string' || !/^[0-9a-fA-F]{64}$/.test(key)) throw new Error('server key: malformed');
  return key;
}

export function wsTransport(url: string): Transport {
  const ws = new WebSocket(url);
  ws.binaryType = 'arraybuffer';
  const bin: ((b: Uint8Array) => void)[] = [];
  const closeCbs: (() => void)[] = [];
  // Only binary protocol payloads enter the connection decoder.
  ws.addEventListener('message', (ev) => {
    if (ev.data instanceof ArrayBuffer) for (const cb of bin) cb(new Uint8Array(ev.data));
  });
  ws.addEventListener('close', () => { for (const cb of closeCbs) cb(); });
  const ready = new Promise<void>((r) => ws.addEventListener('open', () => r()));
  return {
    send: (d) => { void ready.then(() => ws.send(d)); },
    onBinary: (cb) => bin.push(cb),
    onText: () => {},
    onClose: (cb) => closeCbs.push(cb),
    close: () => ws.close(),
  };
}

/** The key, in this tab's `sessionStorage`, naming the candidate build the
 *  page last reloaded itself for. It is not commit state — nothing decides a
 *  commit by it — only what stops a page that reloads and is still on the
 *  old build from reloading again, which an in-memory flag cannot do because
 *  the reload discards it. */
const RELOADED_FOR_KEY = 'tunel-reloaded-for-build';

/** The page as `moveToCandidate` needs it. */
const candidateEnv: CandidateEnv = {
  hasController: () => 'serviceWorker' in navigator && navigator.serviceWorker.controller !== null,
  update: async () => {
    const reg = await navigator.serviceWorker.getRegistration();
    if (!reg) throw new Error('no service-worker registration');
    await reg.update();
  },
  reload: () => location.reload(),
  reloadedFor: () => {
    try { return sessionStorage.getItem(RELOADED_FOR_KEY); } catch { return null; }
  },
  markReloaded: (build) => {
    try { sessionStorage.setItem(RELOADED_FOR_KEY, build); } catch { /* storage refused: reload anyway */ }
  },
};

/** The key, in `localStorage`, holding the request ids whose "Update
 *  installed" result has been drawn once (a JSON array, newest last). It is
 *  `localStorage` and not `sessionStorage` because the point is that a reload
 *  or a later visit does not show the result again. */
const INSTALLED_SEEN_KEY = 'tunel-installed-seen';

function loadInstalledSeen(): string[] {
  try {
    const v: unknown = JSON.parse(localStorage.getItem(INSTALLED_SEEN_KEY) ?? '[]');
    return Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : [];
  } catch { return []; }
}

/** The key, in `localStorage`, holding the root requests whose result this
 *  device has shown to the end (`RootState.done`), for the same reason. */
const ROOT_DONE_KEY = 'tunel-root-done';

function loadRootDone(): string[] {
  try {
    const v: unknown = JSON.parse(localStorage.getItem(ROOT_DONE_KEY) ?? '[]');
    return Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string').slice(-ROOT_DONE_KEEP) : [];
  } catch { return []; }
}

function saveRootDone(ids: readonly string[]): void {
  try { localStorage.setItem(ROOT_DONE_KEY, JSON.stringify(ids)); } catch { /* storage refused: it may show again */ }
}

function saveInstalledSeen(ids: readonly string[]): void {
  try { localStorage.setItem(INSTALLED_SEEN_KEY, JSON.stringify(ids)); } catch { /* storage refused: it may show again */ }
}

/** A deploy result with no card in memory, drawn as a status line in the
 *  landing's deploy slot — the common case after the app reloads onto a new
 *  build, when the stage was consumed and the replay carries only a result.
 *  The slot is the view's; while a card is held the view fills it and this
 *  stays out of the way (`result` is passed as null). A line the operator
 *  dismissed stays dismissed: `renderDeployStatus` answers null for it. */
function drawDeployStatus(root: HTMLElement, result: Parameters<typeof renderDeployStatus>[0] | null): void {
  const slot = root.querySelector('[data-home-deploy]');
  if (!slot) return;
  const old = slot.querySelector('[data-deploy-status]');
  if (!result) { old?.remove(); return; }
  const node = renderDeployStatus(result);
  if (node) slot.replaceChildren(node);
  else old?.remove();
}

/** Reloads when an existing service-worker controller is replaced so the page
 *  uses the replacement's cached bundle immediately. Requiring an existing
 *  controller avoids a first-install reload, and `reloading` prevents a loop. */
function reloadWhenTheWorkerChanges(): void {
  if (!('serviceWorker' in navigator) || !navigator.serviceWorker.controller) return;
  let reloading = false;
  navigator.serviceWorker.addEventListener('controllerchange', () => {
    if (reloading) return;
    reloading = true;
    location.reload();
  });
}

async function main(): Promise<void> {
  reloadWhenTheWorkerChanges();
  const root = document.getElementById('app')!;
  try { assertCrypto(); } catch (e) {
    if (e instanceof CryptoUnsupportedError) { root.textContent = `This browser can't run the secure client: ${e.message}`; return; }
    throw e;
  }
  const keys = await loadOrCreateDeviceKeys();
  const cache = new TraceCache(512);
  let state = await loadPairedState();

  if (!state) {
    const fromFrag = location.hash.includes('#pair=') ? location.hash : undefined;
    let codeConn: Conn | null = null;
    const enter = async (paired: PairedState, conn: Conn | null) => {
      await savePairedState(paired);
      conn?.dispose(); // close the pairing transport before run() opens the resume socket
      location.hash = '';
      await run(paired, keys, cache, root);
    };
    let lastConn: Conn | null = null;
    renderPairing(root, {
      fetchServerKey: () => fetchServerKey(),
      pairByCode: async (serverPubHex, code, onSent) => {
        codeConn?.dispose();
        const conn = new Conn({ keys, cache, connect: () => wsTransport(wsUrlHere()) });
        codeConn = conn;
        try {
          const paired = await conn.pairByCode(serverPubHex, wsUrlHere(), code, onSent);
          lastConn = conn;
          return paired;
        } catch (e) {
          conn.dispose();
          throw e;
        }
      },
      pairByPaste: async (input, name) => {
        const bundle = parseBundle(input);
        const conn = new Conn({ keys, cache, connect: () => wsTransport(bundle.ws_url) });
        try {
          const paired = await conn.pair(bundle, name);
          lastConn = conn;
          return paired;
        } catch (e) {
          conn.dispose();
          throw e;
        }
      },
      onPaired: (paired) => enter(paired, lastConn),
      abandon: () => { codeConn?.dispose(); codeConn = null; },
    }, { fragment: fromFrag });
    return;
  }
  await run(state, keys, cache, root);
}

// Direct consumers can own and await the connected app lifecycle independently
// of the import-time pairing path. The returned handle's `stop()` disposes the
// `Conn` this function builds and never otherwise hands back — the only way a
// caller that does not own the connection can close it and its reconnect
// timer, rather than leaving it retrying a dead server for the life of the
// process.
/** The start of a message asking a parent to pass words to one of its
 *  sub-agents, in that harness's own tool name. The sub-agent is named by its
 *  task, which is how the parent asked for it. */
export function relayDraft(child: { harness?: string; native_task_label?: string; name: string }): string {
  const tool = child.harness === 'codex' ? 'send_message' : 'SendMessage';
  return `Use ${tool} to send your sub-agent "${child.native_task_label ?? child.name}" this message: `;
}

/** The stored display preferences, asked for when the module loads rather
 *  than inside `run`: by the time `run` awaits it the read is long settled,
 *  so the wait is one resolved promise and not a fresh IndexedDB round trip.
 *  A store that cannot be read draws the defaults. */
async function readDisplayPrefs(): Promise<DisplayPrefs> {
  try { return await loadDisplayPrefs(); } catch { return DEFAULT_DISPLAY_PREFS; }
}
/** What the store last answered, kept so a later `run` has something to
 *  draw from at once. */
let displayPrefsLastRead: DisplayPrefs = DEFAULT_DISPLAY_PREFS;
/** Used once, by the page's first `run`. A second `run` in the same page (a
 *  test reopening the app, say) draws from the last answer and asks the store
 *  again without waiting on it: an IndexedDB read waits on a real task, and a
 *  second `run` blocked on one hangs wherever the clock is not real. */
let displayPrefsAtStart: Promise<DisplayPrefs> | null = readDisplayPrefs().then((p) => (displayPrefsLastRead = p));

export async function run(state: NonNullable<Awaited<ReturnType<typeof loadPairedState>>>, keys: Awaited<ReturnType<typeof loadOrCreateDeviceKeys>>, cache: TraceCache, root: HTMLElement, opts: { installedVisibleMs?: number } = {}): Promise<{ stop(): void }> {
  // A page carrying no touch listeners at all leaves every touch to the
  // engine's own gesture arbitration. On iOS the first tap after a text-editing
  // session ends is then claimed natively and never reaches the page, so a
  // control needs a second tap. Registering one document-wide touch listener
  // gives the page a touch-event region and routes the tap as a DOM event.
  // The handler is deliberately empty: registration is the whole mechanism, and
  // passive+capture keeps it out of the way of scrolling and of every other
  // listener.
  document.addEventListener('touchstart', () => {}, { capture: true, passive: true });
  // Everything this app knows, as one value: ten slices, each owned by a
  // module under `model/` that only ever touches its own. `model/app-model.ts`
  // routes an event to its owner and is the only place a rule spanning two of
  // them lives — a lost link disarming the removal mode, a launch reaching
  // navigation, trace, activity and lifecycle at once. What is left here is
  // the shell: the DOM, the connection, and performing the effects a
  // transition asks for.
  let appState: AppState = {
    ...initialState,
    deploy: { ...initialState.deploy, installedSeen: loadInstalledSeen() },
    root: { ...initialState.root, done: loadRootDone() },
  };
  const currentRows = () => rowsUnion(appState.activity.models, appState.finished);
  /** Applies a root transition that may finish a result, saving what is
   *  remembered when it moved. */
  const settleRoot = (next: AppState['root']): void => {
    const before = appState.root.done;
    appState = { ...appState, root: next };
    if (next.done !== before) saveRootDone(next.done);
  };
  // How this phone draws a conversation. Awaited before the first render, so
  // the first screen is drawn the way the operator left it rather than
  // flipping after a frame.
  const firstRead = displayPrefsAtStart;
  displayPrefsAtStart = null;
  let displayPrefs: DisplayPrefs = firstRead !== null ? await firstRead : displayPrefsLastRead;
  // Whether the operator flipped a switch here before a re-read answered; a
  // late answer must not undo their tap.
  let displayPrefsChosen = false;
  // Which bundle this is, carried in the bundle's own bytes. Substituted at
  // build time with the same content-derived name the service worker gives its
  // shell cache, so the header states what is *executing* rather than what has
  // been downloaded. It was read from `caches.keys()` before: the worker fills
  // the new cache during `install`, which happens before any page has reloaded
  // onto the new bundle, so the header could name a build that was not
  // running — on the one indicator used to tell a fix that did not work from a
  // fix that never arrived.
  //
  // No fallback, for the reason the worker has none: a build that fails to
  // substitute it leaves a free identifier and fails loudly, rather than
  // shipping a name that is quietly always the same.
  const buildId: string = __BUILD_ID__;
  const settingsBuildLabel = versionLabel(__APP_VERSION__, __APP_RELEASED__, buildId);
  const conn = new Conn({ keys, cache, connect: () => wsTransport(state.wsUrl) });
  // What each drawn message has learned about its paths. Written by the
  // session view while it draws, which cannot dispatch into the model, and by
  // the two path effects; the requests themselves are `appState.pathLinks`.
  const pathMessages = new PathMessageCache();
  const resolveNextPaths = (modelId: string): void => {
    const nonce = hex(crypto.getRandomValues(new Uint8Array(16)));
    if (!pathRequestAllowed(appState.pathLinks, modelId, nonce)) return;
    const batch = nextCandidates(pathMessages, modelId);
    if (!batch) return;
    dispatch({ kind: 'path-request', modelId, nonce, candidates: batch.candidates, messages: batch.messages });
    try {
      if (!conn.sendResolvePaths(modelId, batch.candidates, nonce)) dispatch({ kind: 'path-request-unsent', nonce });
    } catch {
      dispatch({ kind: 'path-request-unsent', nonce });
    }
  };
  // Whether this app confirms a deploy, per connection (`commitSaw`). Kept
  // outside `appState` because nothing on screen reads it, and never stored:
  // a reload re-derives it from the replay.
  let commitWatch = initialCommitWatch;
  const performCommitStep = (step: CommitStep): void => {
    if (step.kind === 'send-deploy-commit') conn.sendDeployCommit(step.request_id);
    else void moveToCandidate(step.build, candidateEnv);
  };
  const dictation = new DictationController({ conn });

  // Performs the effects a transition asks for. One switch over every
  // `Effect` kind, with a `default` arm that assigns the unhandled value to a
  // `never` binding — that is what actually makes a member added without a
  // matching arm a compile error. A `switch` with no `default` over a union,
  // inside a function returning `void`, compiles clean either way; TypeScript
  // does not require it to be exhaustive there, so without this arm a new
  // `Effect` kind could be added, forgotten here, and silently dropped at
  // runtime with the build still green. This is the whole of the shell's
  // side of the boundary: `model/app-model.ts` decides what to ask for, and
  // nothing below reads or writes state.
  //
  // `conn.sendChat` and `conn.sendLaunch` mint their nonce and hand it back
  // synchronously, and a transition cannot know it ahead of that call — so
  // those two are the effects this returns anything for. The two-signature
  // type below is what keeps that honest: called with an effect statically
  // known to be one of them (a literal, or an `if (effect.kind ===
  // 'send-chat')` narrowing) it types as returning `string`; called with
  // anything else, or with an un-narrowed `Effect`, it types as `void`. A
  // caller cannot get a nonce out of, say, `send-browse` without the compiler
  // seeing exactly that effect's kind first.
  //
  // `subscribe-push` gets its own overload rather than folding into either of
  // the two above: it is `Promise<boolean>`, not `string` and not `void`, and
  // keeping it distinct is what stops a caller mistaking a pending
  // subscription for a chat nonce or for nothing at all. It is also the one
  // effect in this app whose outcome is asynchronous — the composition point
  // awaits it and applies the answer through `pushResult` (`model/alerts.ts`)
  // once it settles, rather than this function or the effect itself writing
  // state from inside the promise.
  function perform(effect: Extract<Effect, { kind: 'subscribe-push' }>): Promise<boolean>;
  function perform(effect: Extract<Effect, { kind: 'send-chat' }>): string | null;
  function perform(effect: Extract<Effect, { kind: 'send-launch' }>): string;
  function perform(effect: Extract<Effect, { kind: 'send-open-app' }>): string;
  function perform(effect: Effect): void;
  function perform(effect: Effect): string | null | void | Promise<boolean> {
    switch (effect.kind) {
      case 'subscribe':
        conn.subscribe(effect.channel, effect.mode);
        break;
      case 'report-error':
        // Installed apps may have no accessible console, so a frame failure
        // also sets visible state (the `frameError` flag `errors.raise`
        // returns alongside this effect); this is what still gets the
        // message to developer tools.
        console.error(effect.message);
        break;
      case 'send-browse':
        conn.sendBrowse(effect.path);
        break;
      case 'send-finished-list':
        conn.sendFinishedChildrenList(effect.parentId, effect.topId, effect.after);
        break;
      case 'send-finished-ids':
        conn.sendFinishedChildrenIds(effect.topId, effect.ids);
        break;
      case 'send-read':
      case 'send-read-window':
        // The nonce `conn.sendRead` mints and returns is not used here: what
        // becomes of a read arrives back as a `file-listing`, a `file-window`
        // or the deadline's `read-unanswered`, each of which names the session
        // rather than the nonce.
        //
        // Nor is the `null` it answers with when the ask was **queued** rather
        // than sent — behind a read already in flight for the same file, which
        // is what the reader does when it reaches for the next window while
        // the last one is still coming. A queued read goes out by itself when
        // that answer lands and says so with `read-queue-released`, so there
        // is nothing to do here and nothing has failed. A read for a
        // *different* file supersedes instead of queueing: the operator has
        // left, and the window they left behind is no longer worth the link.
        conn.sendRead(effect.modelId, effect.path, effect.offset);
        break;
      case 'send-preview':
        // The nonce `conn.sendPreview` mints and returns is not used here, for
        // `send-read`'s reason: what becomes of a preview arrives back as
        // `preview-ready` or as the deadline's `preview-unanswered`, each
        // naming the session rather than the nonce. At most one preview is
        // outstanding on the connection and a second supersedes the first, so
        // there is no queue here to reason about either.
        conn.sendPreview(effect.modelId, effect.path);
        break;
      case 'send-open-app': {
        // Its nonce is reported back to the model here rather than at each
        // call site: an open is raised from a tap, from a return
        // to the page and from the link coming back — three different paths
        // through this function — and the answer is matched against the
        // newest send's nonce alone, so a path that forgot to record it would
        // leave the screen waiting on an answer it then ignores.
        const nonce = conn.sendOpenApp(effect.modelId, effect.path, effect.screen);
        dispatch({ kind: 'app-open-sent', screen: effect.screen, nonce });
        return nonce;
      }
      case 'send-close-app':
        conn.sendCloseApp(effect.modelId, effect.path, effect.screen);
        break;
      case 'save-explorer-location':
        // Not awaited, and nothing on screen waits for it: this is a note for
        // the next time the explorer is opened, and a write that fails costs
        // one reopen at the session root rather than anything in front of the
        // operator now.
        void saveExplorerLocation(effect.modelId, effect.path);
        break;
      case 'forget-explorer-location':
        void forgetExplorerLocation(effect.modelId);
        break;
      case 'reserve-cache':
        cache.reserve(effect.channel, effect.count);
        break;
      case 'expand-gap':
        conn.expandGap(effect.channel, effect.limit);
        break;
      case 'send-chat':
        return conn.sendChat(effect.modelId, effect.text, effect.nativeGeneration);
      case 'send-launch':
        // Dispatches its own `pending` event synchronously, before returning.
        // The nonce it returns is what `ui-launch` records, so the pending
        // event replayed from there is the one that matches — the first,
        // self-dispatched one arrives while nothing is pending yet and is
        // correctly ignored.
        return conn.sendLaunch(effect.path, effect.create, effect.harness, effect.name, effect.coordinator, effect.on);
      case 'send-stop':
        conn.sendStop(effect.modelId);
        break;
      case 'send-resume':
        conn.sendResume(effect.modelId, effect.prompt);
        break;
      case 'send-approval':
        // The nonce `conn.sendApproval` mints and returns is not used today —
        // approval progress and completion arrive back through the `approval`
        // `ConnEvent` it emits synchronously, not from this return value. See
        // `send` in `model/approvals.ts`.
        conn.sendApproval(effect.modelId, effect.requestId, effect.decision, effect.targetKind);
        break;
      case 'send-forget':
        // The nonce `conn.sendForget` mints and returns is not used today —
        // progress and completion arrive back through the `forget` `ConnEvent`
        // it emits synchronously. See `requestForget` in `model/removal.ts`.
        conn.sendForget(effect.modelId);
        break;
      case 'send-forget-many':
        conn.sendForgetMany(effect.modelIds);
        break;
      case 'send-notify':
        // The routing outcome arrives back through the `notify_state` frame
        // (`applyNotifyState` in `model/alerts.ts`), not from this call.
        conn.sendNotify(effect.modelId, effect.on);
        break;
      case 'subscribe-push':
        return subscribePush(conn);
      case 'cancel-usage-deadline':
        conn.cancelUsageDeadline();
        break;
      case 'remember-installed':
        saveInstalledSeen(effect.ids);
        break;
      case 'mark-deploy-key-sent':
        void markDeployKey(effect.publicHex, { sent: true }).catch(() => {});
        break;
      case 'forget-deploy-key':
        void forgetDeployKey(effect.publicHex).catch(() => {});
        break;
      // The root card's green and grey lines, on the deploy line's clock and
      // its test override.
      case 'expire-root-result':
        installedTimers.add(setTimeout(() => {
          settleRoot(rootResultExpired(appState.root, effect.request_id));
          rerender();
        }, opts.installedVisibleMs ?? effect.after_ms));
        break;
      // A root card's own deadline, on the wall clock its `expires_at` is
      // written in.
      case 'expire-root-card':
        installedTimers.add(setTimeout(() => {
          const t = rootCardExpired(appState.root, effect.request_id);
          if (t.state === appState.root) return;
          appState = { ...appState, root: t.state };
          rerender();
        }, Math.max(0, effect.expires_at - Date.now())));
        break;
      case 'expire-deploy-card': {
        // A delay past what a timer can hold would fire at once and take a
        // live card away, so such a card is simply left to its updater.
        if (effect.lifetime_ms > MAX_TIMER_MS) break;
        installedTimers.add(setTimeout(() => {
          const d = deployCardExpired(appState.deploy, effect.request_id);
          if (d === appState.deploy) return;
          appState = { ...appState, deploy: d };
          rerender();
        }, Math.max(0, effect.lifetime_ms)));
        break;
      }
      // A chat's receipt deadline. One per message sent, so the timer leaves
      // the set when it fires rather than accumulating for the app's life.
      case 'expire-chat-receipt': {
        const timer = setTimeout(() => {
          installedTimers.delete(timer);
          const before = appState.chat;
          dispatch({ kind: 'chat-receipt-overdue', nonce: effect.nonce });
          if (appState.chat !== before) rerender();
        }, effect.after_ms);
        installedTimers.add(timer);
        break;
      }
      // An enrolment attempt's key, sent: `deploy_enroll` goes out, or the
      // link cannot carry it. `Conn.sendDeployEnroll` throws when there is
      // no transport. The key is saved either way, so both that and a later
      // silence leave it offered for sending again.
      case 'send-deploy-enroll': {
        let nonce: string;
        try {
          nonce = conn.sendDeployEnroll(effect.publicHex);
        } catch {
          drawIfChanged({ kind: 'enroll-unsent', attempt: effect.attempt });
          break;
        }
        drawIfChanged({ kind: 'enroll-sent', attempt: effect.attempt, nonce });
        break;
      }
      // The wait for that key's echo. One per send, so the timer leaves the
      // set when it fires; the model ignores it unless its attempt is still
      // the one waiting.
      case 'expire-enroll': {
        const timer = setTimeout(() => {
          installedTimers.delete(timer);
          drawIfChanged({ kind: 'enroll-expired', attempt: effect.attempt });
        }, effect.after_ms);
        installedTimers.add(timer);
        break;
      }
      // Settings' two asks. Only a send that says it went nowhere (`false`
      // or `null`) is owed; the status arm asks again on the next `live`.
      case 'send-list-devices':
        dispatch({ kind: 'devices-ask-sent', sent: conn.sendListDevices() !== false });
        break;
      case 'send-usage-limits':
        dispatch({ kind: 'limits-ask-sent', sent: conn.sendUsageLimits() !== null });
        break;
      case 'expire-installed':
        installedTimers.add(setTimeout(() => {
          appState = { ...appState, deploy: installedExpired(appState.deploy, effect.request_id) };
          rerender();
        }, opts.installedVisibleMs ?? effect.after_ms));
        break;
      // The drawn-message cache learns a path request's outcome.
      case 'apply-path-results':
      case 'release-path-messages':
        performPathEffect(pathMessages, effect);
        break;
      // The found screen's own ask settled, or a history ask is due: the
      // model has already decided it is this screen's.
      case 'found-page':
        found?.page(effect.answer);
        break;
      case 'found-silence':
        found?.silence();
        break;
      case 'found-history-wanted':
        found?.historyNow();
        break;
      default: {
        const _exhaustive: never = effect;
        throw new Error(`unhandled effect: ${JSON.stringify(_exhaustive)}`);
      }
    }
  };

  /** The longest delay `setTimeout` takes; a larger one fires at once. */
  const MAX_TIMER_MS = 2 ** 31 - 1;
  const installedTimers = new Set<ReturnType<typeof setTimeout>>();
  // Set by `stop()`. The startup reads `run()` does not await check it, so a
  // read that settles after the app stopped draws nothing.
  let stopped = false;
  // The one timer that keeps "Checked … ago" true while Settings is open.
  let limitsTick: ReturnType<typeof setTimeout> | null = null;
  const armLimitsTick = (ms: number) => {
    if (limitsTick) clearTimeout(limitsTick);
    limitsTick = setTimeout(() => { limitsTick = null; rerender(); }, ms);
  };

  // The found conversation on screen, if one is: it keeps its pages and its
  // refresh timer, so it lives here beside the connection; which ask is out
  // is the model's (`AppState.foundAsk`). Made when the route opens one and
  // closed when the route leaves it, and the model's ask state with it, so an
  // answer to an earlier open of the same row never lands in a later one.
  let found: FoundFollow | null = null;
  const syncFound = (): void => {
    const route = appState.navigation.found;
    if (found && (route === null || found.foundId !== route.foundId)) {
      found.close();
      found = null;
      dispatch({ kind: 'found-closed' });
    }
    if (route !== null && found === null) {
      // Before the constructor, which sends the first ask: opened after it, the model would drop that ask's record and then refuse its answer.
      dispatch({ kind: 'found-opened', foundId: route.foundId });
      found = new FoundFollow(route.foundId, route.ownerId, {
        ask: (foundId, kind, cursor) => {
          const nonce = conn.askFoundTranscript(foundId, cursor);
          dispatch({ kind: 'found-asked', foundId, cursorKind: kind, nonce });
          return nonce;
        },
        askState: () => appState.foundAsk,
        dispatch: (e) => dispatch(e),
        changed: () => rerender(),
      });
    }
  };

  const rerender = () => {
    if (limitsTick) { clearTimeout(limitsTick); limitsTick = null; }
    syncFound();
    const { activity, link, navigation, trace, chat, lifecycle, approvals, removal, alerts, errors, refusals, deploy, root: rootState, devices, bulkRemoval, limits } = appState;
    const rows = currentRows();
    const { openModel, browsing, files, preview } = navigation;
    // Cancel before a render replaces or hides the target composer. Ordinary
    // trace/status redraws of the same conversation preserve the controller
    // and its pointer listener; every route away retires it first.
    const composerModel = openModel !== null && !files && !preview && !navigation.app && !navigation.found
      && navigation.conversationPane !== 'spawned' ? openModel : null;
    if (!dictation.belongsTo(composerModel)) dictation.cancelForNavigation();
    const homeList: ListView = {
      editing: removal.editing, confirming: removal.confirming, notify: new Set(alerts.notify),
      // A tree kept only for a removal still out belongs to its own root; a
      // sheet opened for anyone else must not carry its count.
      finishedRemovalCount: removal.tree.tree?.roots[0] === removal.confirming
        ? removal.tree.finishedCount : undefined,
      canReceiveAlerts: alerts.pushed, forget: removal.forget, frameError: errors.frameError,
      refusals: refusals.refused,
    };
    const deployView: DeployOverlayView | undefined = deploy.card
      ? {
          card: deploy.card,
          ...(visibleResult(deploy) ? { result: visibleResult(deploy)! } : {}),
          verifying: deploy.verifying,
          pinError: deploy.pinError,
          checking: deploy.checking === deploy.card.request_id,
        }
      : undefined;
    // The root card, or the result that replaced it. The title names the
    // asking session when the activity map still lists it.
    const rootName = rootState.card?.model_id !== undefined
      ? rows.find((m) => m.id === rootState.card!.model_id)?.name : undefined;
    const rootView: RootOverlayView | undefined = rootState.card || rootState.result
      ? {
          card: rootState.card,
          ...(rootState.result ? { result: rootState.result } : {}),
          verifying: rootState.verifying,
          pinError: rootState.pinError,
          noKey: rootState.noKey,
          notSent: rootState.notSent,
          inFlight: rootState.inFlight,
          approvalSent: rootState.approvalSent,
          ...(rootName !== undefined ? { sessionName: rootName } : {}),
        }
      : undefined;
    const now = Date.now();
    // A preview sits over the explorer exactly as the explorer sits over the
    // conversation, so it is drawn first and the folder it was opened from
    // stays loaded underneath: going back is a return rather than a request.
    // An app sits over the screen it was opened from — the explorer, or a
    // preview — which stays loaded underneath, so Back is a return.
    if (navigation.app) {
      renderAppFrame(root, navigation.app, handlers);
    }
    else if (preview) {
      renderPreview(root, preview, handlers);
    }
    // The explorer is opened from inside a conversation and sits over it, so
    // it is drawn first and the session it belongs to stays open underneath —
    // closing it is a return rather than a navigation, and the trace is still
    // there when it happens.
    else if (files) {
      renderFiles(root, files, handlers);
    }
    // Over its owner's Spawned pane, which stays open underneath: going back
    // is a return. When the row leaves the activity map the process has
    // exited, and the screen keeps what it drew and says so.
    else if (navigation.found && found) {
      const row = rows.find((m) => m.id === navigation.found!.foundId);
      if (!row) found.rowGone();
      else found.rowBack();
      renderFoundConversation(root, {
        ...found.state, display: displayPrefs, ...(row ? { row } : {}),
      }, handlers);
    }
    // Over the list and under everything opened from a session: settings is
    // reached only from the list, and every other opener clears it, so this
    // sits below the three that belong to a conversation and above the list.
    else if (navigation.settings) {
      renderSettings(root, {
        ...(buildId !== undefined && buildId !== '' ? { buildId: settingsBuildLabel } : {}),
        // The page's own origin, so what is shown cannot disagree with where
        // the frames are actually going.
        server: window.location.host,
        deployEnroll: {
          hasKey: deploy.hasKey, busy: deploy.enrollBusy, resending: deploy.enrollResend, progress: deploy.enrollProgress,
          error: deploy.enrollError, fingerprint: deploy.fingerprint, stage: deploy.keyStage,
        },
        devices,
        display: displayPrefs,
        ...(limits.view ? { limits: limits.view } : {}),
        now,
      }, handlers);
      // "Checked 3 min ago" is a claim about the clock, so it is redrawn as
      // the clock moves past the next minute — and only while it is on the
      // screen. The redraw patches in place, as every redraw of this screen
      // does, so it cannot disturb a PIN being typed.
      if (limits.view?.state === 'answered') {
        const age = Math.max(0, now - limits.view.at);
        armLimitsTick(60_000 - (age % 60_000) + 50);
      }
    }
    else if (browsing) {
      // Which resident holds the folder being shown, if this app can say. The
      // server sends only a count, and it is the count that decides whether a
      // launch here is refused; naming the session is what turns "you cannot
      // launch here" into somewhere to go. Matched on the directory the rows
      // already carry, so a listing whose path the two spell differently
      // leaves it absent rather than pointing at the wrong session.
      const occupant = (browsing.here_sessions ?? 0) > 0
        ? rows.find((m) => m.dir === browsing?.path && m.parent_id === undefined && isLive(m.state))?.id
        : undefined;
      const sameWorkspace = rows.filter((m) => m.parent_id === undefined && m.dir === browsing.path);
      renderBrowser(root, {
        ...browsing,
        ...(appState.launchModels ? { launchModels: appState.launchModels.view } : {}),
        occupied_workspace: sameWorkspace.length > 0 || (browsing.here_sessions ?? 0) > 0,
        resident_names: registeredNames(rows),
        ...(occupant ? { occupant } : {}),
      }, handlers);
    }
    else if (openModel) {
      const channel = conversationChannel(openModel);
      // The cache owns frame identity; observe it here and pass the same array through.
      const session = projectSession({
        state: appState, modelId: openModel, display: displayPrefs,
        frames: cache.frames(channel), removal: homeList,
      });
      const nativePolicy = session.native?.controls;
      const sessionHandlers = unidentifiedOwnerOf(openModel) !== undefined ? {
        ...handlers,
        onOpenContext: undefined, onOpenModelPicker: undefined, onSetHarnessModel: undefined,
        onCompact: undefined, onOpenFiles: undefined,
      } : nativePolicy ? {
        ...handlers,
        onOpenContext: nativePolicy.contextUsage ? handlers.onOpenContext : undefined,
        onOpenModelPicker: nativePolicy.modelSelection ? handlers.onOpenModelPicker : undefined,
        onSetHarnessModel: nativePolicy.modelSelection ? handlers.onSetHarnessModel : undefined,
        onCompact: nativePolicy.compaction ? handlers.onCompact : undefined,
        onOpenFiles: nativePolicy.fileRoot ? handlers.onOpenFiles : undefined,
      } : handlers;
      renderSession(root, openModel, { ...session, pathMessages }, sessionHandlers);
      resolveNextPaths(openModel);
    } else {
      renderWorkspaces(root, groupWorkspaces(rows), handlers, {
        connState: link.connState, notice: activity.notice, warnings: activity.warnings, list: homeList, deploy: deployView, root: rootView, now,
        bulkRemoval, allModels: rows, canCommitBulk: link.connState === 'live',
      });
      drawDeployStatus(root, deploy.card ? null : visibleResult(deploy));
      // The clock and the memory start only when the line is really there to
      // be read: on the landing, in a page that is visible.
      if (deploy.installedPending !== null && document.visibilityState !== 'hidden'
        && root.querySelector('[data-deploy-result="installed"]')) {
        const t = installedDrawn(appState.deploy);
        appState = { ...appState, deploy: t.state };
        for (const eff of t.effects) perform(eff);
      }
      // The same rule for a root result that clears itself.
      if (appState.root.timed !== null && !appState.root.timed.started && document.visibilityState !== 'hidden'
        && root.querySelector('[data-root-result]')) {
        const t = rootResultDrawn(appState.root);
        appState = { ...appState, root: t.state };
        for (const eff of t.effects) perform(eff);
      }
    }
  };
  // Frame bursts are coalesced; interaction, status, and action-outcome renders
  // remain synchronous.
  const scheduleRerender = coalesceRerender(rerender);
  // Every handler that touches more than one slice goes through here — taking
  // the same route the connection's events do, so every cross-slice rule stays
  // in one module — along with the reader's two asks, which are a pair whose
  // difference is only legible where both are declared (see `UiEvent`). A
  // handler that touches one slice only still calls its owner directly, just
  // below. Rendering is left to the caller, which knows whether it has more to
  // do in the same turn.
  const dispatch = (e: AppEvent): void => {
    const { state: next, effects } = apply(appState, e);
    appState = next;
    for (const eff of effects) perform(eff);
  };
  // For a step the shell reports on its own, outside any handler or
  // connection event: drawn only when the model took it, and drawn before its
  // effects run, so each step of the enrolment ceremony is on screen in the
  // order it happened.
  const drawIfChanged = (e: AppEvent): void => {
    const { state: next, effects } = apply(appState, e);
    const changed = next !== appState;
    appState = next;
    if (changed) rerender();
    for (const eff of effects) perform(eff);
  };
  const handlers = {
    // Leaves the list, clears the gap belonging to the route being left, and
    // retires the removal feedback that belonged to the list visit.
    onOpenModel: (id: string) => { dispatch({ kind: 'ui-open-session', modelId: id }); rerender(); },
    onOpenSpawnedPane: (ownerId: string) => {
      dispatch({ kind: 'ui-open-spawned-pane', ownerId });
      rerender();
    },
    onShowConversationPane: (ownerId: string) => {
      dispatch({ kind: 'ui-show-conversation-pane', ownerId });
      rerender();
    },
    onOpenSpawnedChild: (parentId: string, childId: string) => {
      dispatch({ kind: 'ui-open-spawned-child', parentId, childId });
      rerender();
    },
    onListFinishedChildren: (parentId: string, topId: string, after?: string) => {
      dispatch({ kind: 'ui-list-finished-children', parentId, topId,
        ...(after !== undefined ? { after } : {}) });
      rerender();
    },
    onOpenFoundProcess: (ownerId: string, foundId: string) => {
      dispatch({ kind: 'ui-open-found', ownerId, foundId });
      rerender();
    },
    onFoundEarlier: (foundId: string) => { if (found?.foundId === foundId) found.earlier(); },
    onFoundLatest: (foundId: string) => { if (found?.foundId === foundId) found.latest(); },
    // The gap belongs to the trace route being left and must not survive
    // navigation away from it — two slices, so it routes through the
    // composition point like the other cross-slice handlers.
    onBack: () => { dispatch({ kind: 'ui-back' }); rerender(); },
    onSend: (modelId: string, text: string, nativeGeneration?: number) => {
      const t = sendChat(appState.chat, modelId, text, nativeGeneration);
      appState = { ...appState, chat: t.state };
      // `perform`'s `send-chat` arm calls `conn.sendChat` and returns its
      // nonce synchronously; `recordSent` applies in this same turn, before
      // an acknowledgement can arrive for it. With no link it returns `null`
      // and the message is marked undelivered at once, under an identity of
      // its own minted here, since no wire nonce exists for it.
      for (const eff of t.effects) {
        if (eff.kind === 'send-chat') {
          const nonce = perform(eff);
          if (nonce !== null) {
            const sent = recordSent(appState.chat, eff.modelId, eff.text, nonce);
            appState = { ...appState, chat: sent.state };
            for (const deadline of sent.effects) perform(deadline);
          } else {
            appState = {
              ...appState,
              chat: notSent(appState.chat, eff.modelId, eff.text, hex(crypto.getRandomValues(new Uint8Array(8)))),
            };
          }
        } else {
          perform(eff);
        }
      }
      // Chat sends emit no synchronous pending event, so clearing the previous
      // delivery result needs an explicit render.
      rerender();
    },
    // What the composer is holding, as the composer says it — one slice, so it
    // calls its owner directly, and deliberately no render: this fires on
    // every keystroke, and drawing on each one would rebuild the trace tail
    // under the reader while they type. Nothing on screen depends on it until
    // a session's shell is next built from scratch, which is exactly when
    // `rerender` reads it back.
    onDraftChanged: (modelId: string, text: string) => {
      appState = { ...appState, chat: draftChanged(appState.chat, modelId, text) };
    },
    onDictationPointerDown: (
      modelId: string,
      target: Parameters<DictationController['pointerDown']>[1],
      event: PointerEvent,
    ) => dictation.pointerDown(modelId, target, event),
    onAskParentRelay: (ownerId: string, childId: string) => {
      const child = currentRows().find((m) => m.id === childId);
      if (!child) return;
      // Whatever the operator had half-typed to the parent stays, after it.
      const typed = appState.chat.drafts.get(ownerId);
      const draft = typed ? `${relayDraft(child)}${typed}` : relayDraft(child);
      appState = { ...appState, chat: draftChanged(appState.chat, ownerId, draft) };
      // The owner's own conversation, opened afresh: Back from a grandchild
      // would land on its parent child, which cannot relay. The draft waits in
      // the owner's composer, which is built fresh for that conversation.
      dispatch({ kind: 'ui-open-session', modelId: ownerId });
      rerender();
    },
    // Stop progress and completion arrive through connection events; this app
    // requests stop mode only.
    onStop: (modelId: string) => {
      const t = requestStop(appState.lifecycle, modelId);
      appState = { ...appState, lifecycle: t.state };
      for (const eff of t.effects) perform(eff);
    },
    onCancelNative: (modelId: string, nativeGeneration: number) => {
      const rows = currentRows();
      const row = rows.find((model) => model.id === modelId);
      if (!row || row.execution_kind !== 'native' || row.native_generation !== nativeGeneration) return;
      const controls = nativeControls(row, descendants(rows, modelId).length > 0);
      const current = appState.lifecycle.nativeCancellations.get(modelId);
      if (controls.cancellation !== 'enabled'
        || (current?.nativeGeneration === nativeGeneration && current.state === 'pending')) return;
      conn.sendCancelNative(modelId, nativeGeneration);
    },
    // Resume emits pending synchronously; later events update the same
    // per-session state.
    onResume: (modelId: string, prompt?: string) => {
      const t = requestResume(appState.lifecycle, modelId, prompt);
      appState = { ...appState, lifecycle: t.state };
      for (const eff of t.effects) perform(eff);
    },
    // The connection walks the gap in pages — one reply cannot carry an
    // arbitrary span of history — and reports what is still missing as it
    // goes, so this only has to start it. `expandGap` (`model/trace.ts`) is
    // what fixes the two effects' order: room has to be reserved before the
    // walk is asked for, not after.
    onExpandGap: (channel: string, limit?: number) => {
      const t = expandGap(appState.trace, channel, limit);
      appState = { ...appState, trace: t.state };
      for (const eff of t.effects) perform(eff);
    },
    // Leaving removal mode closes its confirmation and retires its outcome.
    onToggleEdit: () => {
      appState = { ...appState, removal: toggleEdit(appState.removal).state };
      rerender();
    },
    // Opening the sheet may start a walk of the resident's tree, and the
    // tree removal's request, its ids and the sheet span three slices.
    onConfirmForget: (modelId: string | null) => {
      dispatch({ kind: 'ui-confirm-forget', modelId });
      rerender();
    },
    // Forget events report progress, while the activity map remains
    // authoritative for removing the session row. A single forget's pending
    // nonce lives in the connection alone, so this asks it and passes the
    // answer along; the model guards the tree and bulk removals itself.
    onForget: (modelId: string) => {
      dispatch({ kind: 'ui-forget', modelId, forgetPending: conn.hasPendingForget(modelId) });
      rerender();
    },
    onBulkEdit: (scope: BulkRemovalScope) => {
      appState = { ...appState, bulkRemoval: enterBulkSelection(appState.bulkRemoval, scope) };
      rerender();
    },
    onBulkToggle: (modelId: string) => {
      appState = { ...appState, bulkRemoval: toggleBulkSelection(
        appState.bulkRemoval, modelId, currentRows(),
      ) };
      rerender();
    },
    onBulkSelectAll: () => {
      appState = { ...appState, bulkRemoval: selectAllBulkSelection(
        appState.bulkRemoval, currentRows(),
      ) };
      rerender();
    },
    onBulkConfirm: () => {
      const bulk = appState.bulkRemoval;
      // A Spawned pane selects only leaves (`isBulkRemovalEligible`), so
      // there is no tree to walk and every selected row has a parent.
      if (bulk.scope?.kind === 'children') {
        appState = { ...appState, bulkRemoval: confirmBulkSelection(bulk) };
        rerender();
        return;
      }
      const rows = currentRows();
      const roots = [...bulk.selected].filter((id) =>
        rows.find((row) => row.id === id)?.parent_id === undefined);
      const walked = beginTreeRemoval(bulk, roots, rows);
      appState = { ...appState, bulkRemoval: walked.state };
      for (const effect of walked.effects) perform(effect);
      rerender();
    },
    onBulkCancel: () => {
      appState = { ...appState, bulkRemoval: cancelTreeRemoval(
        cancelBulkConfirmation(appState.bulkRemoval),
      ).state };
      rerender();
    },
    onBulkExit: () => {
      appState = { ...appState, bulkRemoval: leaveBulkSelection(appState.bulkRemoval) };
      rerender();
    },
    onBulkSend: () => {
      let bulk = appState.bulkRemoval;
      if (appState.link.connState !== 'live' || !bulk.active || !bulk.confirming
        || bulk.selected.size === 0 || bulk.request?.state === 'pending') return;
      // The one confirmation is one removal, sent as however many signed
      // requests it takes; deepest first, so a batch never names a parent
      // whose children are still waiting in a later one. Conn emits a
      // nonce-bearing pending event synchronously, which captures this exact
      // selection before a later view can change it.
      const rows = currentRows();
      const prepared = bulk.tree && bulk.scope
        ? prepareTreeRemovalSend(bulk, rows,
            (root, all) => isBulkRemovalEligible(root, bulk.scope!, all))
        : { state: bulk, modelIds: deepestFirst([...bulk.selected], rows) };
      if (prepared.state !== bulk) {
        bulk = prepared.state;
        appState = { ...appState, bulkRemoval: bulk };
        rerender();
      }
      const ids = prepared.modelIds;
      if (ids.length === 0) return;
      conn.sendForgetMany(ids);
      // Confirming is the last step on the landing: the
      // selection goes at once, and the rows leave with the next activity map.
      // Only after the send — its pending event is what captured the request,
      // and that needs the confirmation still open. The request survives the
      // leaving, so a refusal or a silence is still reported, once, on the
      // landing. A Spawned pane reports in place, so it stays selecting.
      if (bulk.scope?.kind !== 'children') {
        appState = { ...appState, bulkRemoval: leaveBulkSelection(appState.bulkRemoval) };
        rerender();
      }
    },
    // Bell state changes only when the server returns its `notify_state`.
    // Enabling a bell also supplies the user gesture needed to establish a
    // missing device-level push subscription; existing subscriptions are reused.
    onSetNotify: (modelId: string, on: boolean) => {
      const t = setNotify(appState.alerts, modelId, on);
      appState = { ...appState, alerts: t.state };
      for (const eff of t.effects) {
        if (eff.kind === 'subscribe-push') {
          // `subscribe-push` is the one effect whose outcome does not arrive
          // through a `ConnEvent` — nothing on the wire answers it — so this
          // is the one place that awaits `perform`'s return and applies it
          // through `pushResult` (`model/alerts.ts`) once it settles, rather
          // than the effect itself writing `pushed`. Rerender when it
          // settles so the resulting capability is shown; a failed retry may
          // leave `pushed` unchanged.
          void perform(eff).then((ok) => {
            appState = { ...appState, alerts: pushResult(appState.alerts, ok) };
            rerender();
          });
        } else {
          perform(eff);
        }
      }
    },
    // Approval progress and completion arrive through connection events, which
    // is where the card's own status comes from; nothing is recorded here
    // optimistically, because the request stays pending until the control
    // plane says otherwise.
    onApproval: (modelId: string, requestId: string, decision: ApprovalDecision, targetKind?: 'write_grant') => {
      const t = sendApproval(appState.approvals, modelId, requestId, decision, targetKind);
      appState = { ...appState, approvals: t.state };
      for (const eff of t.effects) perform(eff);
    },
    // Opening the browser also drops the launch notice over the list and the
    // removal feedback that belonged to that list visit.
    onOpenBrowser: () => { dispatch({ kind: 'ui-open-browser' }); rerender(); },
    onBrowse: (path: string) => { perform({ kind: 'send-browse', path }); },
    onLaunch: (path: string, create: boolean, harness: Harness, name: string, coordinator: boolean, on?: LaunchOn) => {
      // Whatever the last attempt from this screen could not do is not what
      // this one is doing, so its error goes first.
      appState = { ...appState, navigation: clearBrowseError(appState.navigation).state };
      // `conn.sendLaunch` dispatches its own pending event synchronously and
      // returns the nonce, so — exactly as `onSend` does for a chat — the
      // nonce has to be recorded in the same turn, before any acknowledgement
      // can arrive to match it. `ui-launch` records it and replays that
      // pending event through the launch fan-out, which is the point at which
      // it is this device's own launch rather than an unrecognized one.
      const nonce = perform({ kind: 'send-launch', path, create, harness, name, coordinator, ...(on ? { on } : {}) });
      // What a refusal or a silence will call this resident: the name typed,
      // or for an empty field the one the server is expected to give it.
      const typed = name.trim();
      const goesBy = typed !== '' ? typed : predictLaunchName(path, currentRows()) ?? null;
      dispatch({ kind: 'ui-launch', nonce, name: goesBy });
      rerender();
    },
    // Asked afresh every time a row is chosen, so a model pulled or used since
    // the last ask is on the list. With no link to ask on, the answer is the
    // one a silence gets.
    onAskLaunchModels: (row: LaunchRow) => {
      dispatch({ kind: 'launch-models-asked', row, nonce: conn.askLaunchModels(row) });
      rerender();
    },
    onCloseBrowser: () => {
      appState = { ...appState, navigation: closeBrowser(appState.navigation).state };
      rerender();
    },
    // The way into a session's files, and the whole of why the folder button
    // in the session header is drawn at all: `onOpenFiles` is optional on
    // `Handlers` and `renderSession` draws nothing where it is absent, so a
    // build that does not wire it here has no way in and every unit test
    // stays green.
    //
    // Asynchronous, and it opens only once the answer is in. Where the
    // operator was last is in IndexedDB, which is a read this side must do
    // before it can say what to ask the server for; opening at the root first
    // and correcting afterwards would show them a folder they did not choose
    // and spend a round trip on it. A store that cannot be read opens at the
    // root rather than not opening at all — the button must never do nothing.
    // One slice, so it calls its owner directly rather than earning a
    // `UiEvent` — that union is for handlers that fan out across two.
    // Settings asks for the device listing and the weekly limits on the way
    // in, every time (`ui-open-settings`). Neither answer is published or
    // kept, so what the screen last held is as old as the last visit; nothing
    // asks in the background — the operator chose "When Settings opens".
    onOpenSettings: () => {
      dispatch({ kind: 'ui-open-settings' });
      rerender();
    },
    onCheckLimits: () => {
      dispatch({ kind: 'ui-check-limits' });
      rerender();
    },
    // The slide that takes another phone's access away. The nonce is minted by
    // the send and recorded against the row here rather than arriving as an
    // event, so the row it belongs to starts waiting in the same tick the
    // frame goes out — a spinner that appeared one round trip later would
    // leave the control live long enough to be slid twice.
    // A name for the device in hand. The view has already trimmed it and
    // checked it against the two refusals; the server checks again and
    // answers with the listing or a refusal.
    onRenameDevice: (name: string) => {
      if (!conn.sendRenameDevice(name)) return false;
      appState = { ...appState, devices: renameAsked(appState.devices).state };
      rerender();
      return true;
    },
    onRevoke: (deviceId: string) => {
      const nonce = conn.sendRevoke(deviceId);
      // Not sent: the row is left as it was, with no spinner waiting on an
      // answer that cannot come.
      if (nonce === null) { rerender(); return; }
      dispatch({ kind: 'revoke-sent', deviceId, nonce });
      rerender();
    },
    onSetDisplayPref: (key: keyof DisplayPrefs, on: boolean) => {
      displayPrefsChosen = true;
      displayPrefs = { ...displayPrefs, [key]: on };
      // What a later `run` in this page starts from, so it opens on the
      // operator's choice rather than on the store's older answer.
      displayPrefsLastRead = displayPrefs;
      rerender();
      void saveDisplayPrefs(displayPrefs).catch(() => {});
    },
    onCloseSettings: () => {
      dispatch({ kind: 'ui-close-settings' });
      rerender();
    },
    onOpenContext: (modelId: string) => {
      appState = { ...appState, navigation: openCompact(appState.navigation, modelId).state };
      rerender();
    },
    onCloseCompact: () => {
      appState = { ...appState, navigation: closeCompact(appState.navigation).state };
      rerender();
    },
    // The tap that actually asks. Separate from opening the sheet: the sheet is
    // the confirmation and this is the act, and a control wired to the former
    // and not the latter is the present-wired-inert failure this app has found
    // the hard way more than once.
    onCompact: (modelId: string) => {
      conn.sendCompact(modelId);
      rerender();
    },
    onOpenModelPicker: (modelId: string) => {
      appState = { ...appState, navigation: openModelPicker(appState.navigation, modelId).state };
      rerender();
    },
    onCloseModelPicker: () => {
      appState = { ...appState, navigation: closeModelPicker(appState.navigation).state };
      rerender();
    },
    // The tap that picks is the tap that asks — there is no confirm step, the
    // way the harness chooser launches on the tap that names a harness.
    //
    // The sheet is closed *before* the send, and the state write below reads
    // the live `appState` binding rather than one captured beforehand: the
    // send emits its `pending` event synchronously, which this app applies —
    // capturing what the resident was reported to be running at that instant,
    // which is the value the arrow later clears against. A snapshot taken
    // before the send and assigned after it would discard exactly that.
    onSetHarnessModel: (modelId: string, harnessModel: string) => {
      appState = { ...appState, navigation: closeModelPicker(appState.navigation).state };
      conn.sendSetHarnessModel(modelId, harnessModel);
      rerender();
    },
    onOpenFiles: (modelId: string) => {
      const open = (path: string | null) => {
        // The store read is asynchronous, so the operator can be somewhere
        // else by the time it answers — back on the list, or in another
        // conversation. The explorer belongs to one session and would
        // otherwise open over whichever screen they went to.
        if (appState.navigation.openModel !== modelId) return;
        const t = openFiles(appState.navigation, modelId, path ?? '');
        appState = { ...appState, navigation: t.state };
        for (const eff of t.effects) perform(eff);
        rerender();
      };
      void loadExplorerLocation(modelId).then(open, () => open(null));
    },
    // A path in a reply. A page or an app manifest — the names a row tap
    // opens as an app (`opensAsApp`) — opens as the app, by the row tap's own
    // route, with its switch on. The operator: "the better experience is to
    // open the app first with the toggle on." Anything else: the explorer for
    // that resident, then the path asked for. The control plane decides
    // whether it exists and is inside.
    onOpenPathLink: (modelId: string, path: string) => {
      if (opensAsApp(path.slice(path.lastIndexOf('/') + 1))) {
        handlers.onOpenApp(modelId, path);
        return;
      }
      const t = openPathLink(appState.navigation, modelId, path);
      appState = { ...appState, navigation: t.state };
      for (const eff of t.effects) perform(eff);
      rerender();
    },
    // The three asks the explorer makes, each one slice, each calling its
    // owner directly. What separates them is only what they say about
    // `offset` — see `send-read` in `model/types.ts`; the control plane
    // decides what the answer is, and none of them decides it here.
    onListDir: (modelId: string, path: string) => {
      const t = listDir(appState.navigation, modelId, path);
      appState = { ...appState, navigation: t.state };
      for (const eff of t.effects) perform(eff);
      rerender();
    },
    onReadFile: (modelId: string, path: string, offset: number) => {
      const t = readFile(appState.navigation, modelId, path, offset);
      appState = { ...appState, navigation: t.state };
      for (const eff of t.effects) perform(eff);
      rerender();
    },
    // The rail, carried and let go. A jump and not another read: it names an
    // offset the operator chose, which joins on to nothing the reader is
    // holding, so the span is emptied at the ask and the answer lands in a
    // fresh one. Left as an ordinary read, the answer would abut nothing,
    // `admit` would discard it, and the rail would move the ball and no text.
    onJumpTo: (modelId: string, path: string, offset: number) => {
      dispatch({ kind: 'read-jump', modelId, path, offset });
      rerender();
    },
    // Scrolling, which is the whole of how an ordinary file is read: the next
    // window, the one above, or one inside the span whose text was dropped.
    // A `read-window` and not a `read-jump` — the answer abuts what is held and
    // joins on to it, where a jump throws the span away to receive one.
    onReadWindow: (modelId: string, path: string, offset: number) => {
      dispatch({ kind: 'read-window', modelId, path, offset });
      rerender();
    },
    // The reader has come to rest. One slice, so it calls its owner directly —
    // and only when something actually changed, since a reader below the window
    // cap reports its stillness and has nothing taken away.
    onReaderIdle: (
      modelId: string, path: string, keepNear: 'top' | 'bottom',
      heights: readonly WindowHeight[],
    ) => {
      const t = readerIdle(appState.navigation, { modelId, path, keepNear, heights });
      if (t.state === appState.navigation) return;
      appState = { ...appState, navigation: t.state };
      rerender();
    },
    onOpenPath: (modelId: string, path: string) => {
      const t = openPath(appState.navigation, modelId, path);
      appState = { ...appState, navigation: t.state };
      for (const eff of t.effects) perform(eff);
      rerender();
    },
    onCloseFiles: () => {
      appState = { ...appState, navigation: closeFiles(appState.navigation).state };
      rerender();
    },
    // A PDF, shown as the document it is. The size travels from the
    // row that was tapped because the screen needs it before any answer
    // arrives — and because a file over the server's own ceiling is refused
    // here rather than asked for: that refusal has no shape on the wire, so
    // asking would buy a ten-second silence instead of a sentence naming the
    // size.
    onPreview: (modelId: string, path: string, total: number) => {
      const t = openPreview(appState.navigation, modelId, path, total);
      appState = { ...appState, navigation: t.state };
      for (const eff of t.effects) perform(eff);
      rerender();
    },
    onClosePreview: () => {
      appState = { ...appState, navigation: closePreview(appState.navigation).state };
      rerender();
    },
    // A folder, or a page, opened as an app on a fresh screen. The screen id
    // is minted here because the model may not touch `crypto`: 128 random
    // bits, kept by every automatic reopen of this screen and by its close.
    onOpenApp: (modelId: string, path: string) => {
      const screen = hex(crypto.getRandomValues(new Uint8Array(16)));
      const t = openApp(appState.navigation, modelId, path, screen);
      appState = { ...appState, navigation: t.state };
      for (const eff of t.effects) perform(eff);
      rerender();
    },
    // Back: the screen it was opened from, and the app stopped.
    onCloseApp: () => {
      const t = closeApp(appState.navigation);
      appState = { ...appState, navigation: t.state };
      for (const eff of t.effects) perform(eff);
      rerender();
    },
    // The App switch off: the tapped file's text over the app, which stays
    // framed and running underneath. Its read is an ordinary one, and every
    // answer to it lands in the app screen's own reader state, never in the
    // listing.
    onOpenAppSource: () => {
      const t = openAppSource(appState.navigation);
      appState = { ...appState, navigation: t.state };
      for (const eff of t.effects) perform(eff);
      rerender();
    },
    // The App switch on again: the app, exactly as it was left.
    onCloseAppSource: () => {
      appState = { ...appState, navigation: closeAppSource(appState.navigation).state };
      rerender();
    },
    // Unlike every other handler above, what this does is not a pure
    // transition through `apply`: unwrapping the deploy key under a PIN is
    // local, asynchronous Argon2id work with no frame going out on the
    // failing path, so there is no `ConnEvent` for a transition to react to.
    // `conn.sendDeployResponse` does the whole thing — unwrap, sign, send —
    // and this only bookends it: mark verifying before, and once it settles,
    // apply whichever of `approved`/`pinFailed` its answer means.
    onDeployApprove: (requestId: string, pin: string) => {
      appState = { ...appState, deploy: approving(appState.deploy) };
      rerender();
      void conn.sendDeployResponse(requestId, pin).then((nonce) => {
        // The operator may have moved on to a newer card while the PIN was
        // being unwrapped — Argon2id is deliberately slow. An answer for a
        // request that is no longer the one on screen must not resurrect
        // verifying/pinError over a card nobody is looking at any more.
        if (appState.deploy.card?.request_id !== requestId) return;
        appState = { ...appState, deploy: (nonce !== null ? approved : pinFailed)(appState.deploy) };
        rerender();
      });
    },
    // The root card's approve, bookended the way the deploy card's is: the
    // unwrap is local and slow, and nothing goes out when the PIN is wrong.
    onRootApprove: (command: RootCommand, pin: string) => {
      const requestId = command.request_id;
      appState = { ...appState, root: rootApproving(appState.root) };
      rerender();
      void conn.answerRoot(command, 'approve', pin).then((sent) => {
        if (appState.root.card?.request_id !== requestId) return;
        // Only a PIN that did not unwrap the key reads as a wrong PIN. A card
        // that changed under the unwrap has already been cleared or rebuilt,
        // so nothing is said about the PIN. A device with no deploy key gets
        // the Settings screen's sentence for that, not a PIN line.
        const next = 'nonce' in sent ? rootSent
          : sent.notSent === 'changed' ? rootSendFailed
            : sent.notSent === 'no-key' ? rootNoKey
              : rootPinFailed;
        appState = { ...appState, root: next(appState.root) };
        rerender();
      });
    },
    onRootResultDismissed: (requestId: string) => {
      settleRoot(rootResultDismissed(appState.root, requestId));
      rerender();
    },
    onRootDecline: (command: RootCommand) => {
      const requestId = command.request_id;
      if (appState.root.inFlight) return;
      appState = { ...appState, root: rootDeclining(appState.root) };
      rerender();
      void conn.sendRootResponse(command, 'decline').then((nonce) => {
        if (nonce !== null || appState.root.card?.request_id !== requestId) return;
        appState = { ...appState, root: rootSendFailed(appState.root) };
        rerender();
      });
    },
    // The enrolment ceremony: generate a fresh deploy keypair, wrap it under
    // the PIN the operator just chose (and typed a second time — the view's
    // job, not this handler's), save it, and send it. `pin` reaches here
    // already confirmed against its own second entry by
    // `views/deploy-enroll.ts`; nothing here re-checks that, the same
    // division `onDeployApprove` draws between what the view validates and
    // what this handler does with local crypto and the wire.
    //
    // Guarded against re-entrancy by the model, in front of any DOM control
    // that might also guard it: `ui-deploy-enroll` is refused while one
    // attempt is already wrapping or awaiting its fingerprint, and the
    // handler then starts no second key, rather than superseding the first
    // `deploy_enroll` mid-ceremony and orphaning whatever it was doing. Each
    // step it reports names its attempt, and the model takes only the
    // current attempt's.
    onDeployEnroll: (pin: string) => {
      const before = appState.deploy.enrollAttempt;
      dispatch({ kind: 'ui-deploy-enroll' });
      if (appState.deploy.enrollAttempt === before) return;
      const attempt = appState.deploy.enrollAttempt;
      rerender();
      void (async () => {
        // Generating, wrapping, and saving the key is one failure domain:
        // any of the three failing means no key exists to send, and
        // `hasKey` must stay whatever it already was.
        //
        // Every step after an `await` returns at once once the app has
        // stopped: a stopped app saves nothing, sends nothing and draws
        // nothing, however late its wrap or its save completes.
        let pair: ReturnType<typeof generateDeployKey>;
        try {
          pair = generateDeployKey();
          // `scheduleRerender` (not a direct `rerender()`) because a real
          // wrap calls this up to 10000 times — but see
          // `test/app-deploy-enroll.test.ts`'s "onProgress callback is
          // genuinely invoked" for a finding worth knowing before assuming
          // this paints live: the vendored Argon2id's own yield
          // (`nextTick` in `argon2.js`) is microtask-only, which starves
          // the macrotask `requestAnimationFrame` sits on for the whole
          // computation, so no *scheduled* tick from mid-wrap has a real
          // chance to run before the wrap itself finishes. The callback is
          // still invoked with real values throughout — the last one,
          // fraction `1`, lands synchronously and survives into
          // `enroll-key-saved`'s own direct render just below.
          const wrapped = await wrapDeployKey(pair.signPriv, pin, (fraction) => {
            if (stopped) return;
            const was = appState;
            dispatch({ kind: 'enroll-progress', attempt, fraction });
            if (appState !== was) scheduleRerender();
          });
          if (stopped) return;
          // The public half is kept beside the sealed secret, marked not yet
          // sent, so a reload at any point can send this same key again.
          await saveDeployKey({ ...wrapped, public_hex: hex(pair.signPub), sent: false, done: false });
        } catch {
          if (stopped) return;
          drawIfChanged({ kind: 'enroll-key-failed', attempt });
          return;
        }
        if (stopped) return;
        // The key is genuinely saved from here on, independent of whatever
        // the send that follows does or does not manage: a send failure must
        // not read as "no key was ever created."
        drawIfChanged({
          kind: 'enroll-key-saved', attempt,
          publicHex: hex(pair.signPub), fingerprint: deployFingerprint(pair.signPub),
        });
      })();
    },
    // The stored key, sent once more after a reload or a silence. The same
    // public key: nothing is generated, and no PIN is asked for.
    onDeployResend: () => {
      const before = appState.deploy.enrollAttempt;
      dispatch({ kind: 'ui-deploy-resend' });
      if (appState.deploy.enrollAttempt !== before) rerender();
    },
    onDeployKeyDone: () => {
      const publicHex = appState.deploy.keyPublicHex;
      appState = { ...appState, deploy: deployKeyDone(appState.deploy) };
      rerender();
      if (publicHex !== null) void markDeployKey(publicHex, { done: true }).catch(() => {});
    },
  };

  // The document this view has already been sent to, or tried to be. See the
  // one-shot check in `handOffDocument`.
  let navigatedFor: string | null = null;

  /** Sends the operator to the PDF they tapped, in this same view.
   *
   *  **A PDF is not shown in the app, and not opened beside it either.** On the
   *  operator's phone a framed PDF is its first page and nothing more — no
   *  scroll, no zoom — so it goes to the engine's own viewer, which does both.
   *  An earlier version opened a context of its own; tunel is launched from the
   *  home screen, so it runs with no browser chrome, and the view that appeared
   *  had no way back to the app at all. The operator chose this: one view, so
   *  that the ordinary edge-swipe returns them to where they were.
   *
   *  `assign` and never `replace`: the entry this app is sitting on is exactly
   *  what the way back has to land on, and replacing it is what would leave
   *  them with nowhere to go.
   *
   *  **The screen is closed and drawn before the navigation, and that ordering
   *  is the whole of what makes the return useful.** A document restored from
   *  the engine's page cache comes back as it was left; left as the preview
   *  screen, the way back would land on a screen for a document they have just
   *  finished reading, rather than on the folder they opened it from.
   *
   *  Returns whether it navigated. A refusal leaves the preview screen up, and
   *  its own PDF branch draws the one control that finishes the job by hand. */
  const handOffDocument = (): boolean => {
    const p = appState.navigation.preview;
    if (!p || p.refused !== undefined || p.unanswered === true) return false;
    if (p.kind !== 'pdf' || p.token === undefined || p.token === '') return false;
    const url = `/preview/${p.token}`;
    // **Tried once per token, and that is not belt and braces.** This runs on
    // every event the link delivers. A successful navigation ends the document
    // so re-entry never arises — but a *refused* one puts the screen back with
    // the token still on it, and without this every trace frame and heartbeat
    // that followed would tear that screen down, try again and rebuild it. A
    // control rebuilt under a finger can be missed mid-tap, and a token that
    // expires between attempts turns a retry into a navigation to a refusal
    // nobody asked for.
    if (navigatedFor === url) return false;
    navigatedFor = url;
    // Closed and drawn first, so the document the engine caches on the way out
    // is the folder — then put back if the navigation is refused, because a
    // screen dismissed for a document that never arrived leaves the operator
    // on a folder wondering what their tap did.
    const before = appState;
    appState = { ...appState, navigation: closePreview(appState.navigation).state };
    rerender();
    try {
      window.location.assign(url);
    } catch {
      // An engine that will not navigate is not a failure to report: the
      // screen carries the one control that does the same thing by hand.
      appState = before;
      rerender();
      return false;
    }
    return true;
  };

  conn.on((e: ConnEvent) => {
    // Before the model sees the event, so a commit is decided on what this
    // connection has carried and nothing the screen is doing can delay it.
    if (e.kind === 'status' && e.state === 'live') commitWatch = commitConnected(commitWatch);
    if (e.kind === 'frame') {
      const t = commitSaw(commitWatch, e.frame, buildId);
      commitWatch = t.watch;
      for (const step of t.steps) performCommitStep(step);
    }
    // Direct dictation results belong to the DOM-owning controller. The app
    // model deliberately treats them as no-ops so transcript text never
    // becomes persisted model state outside the ordinary draft callback.
    dictation.accept(e);
    // A silence or a busy answer changes no visible text, so nothing is
    // redrawn. A later draw may retry; this event itself must not spin up
    // another request.
    if (e.kind === 'resolve-paths-unanswered' || (e.kind === 'resolve-paths' && 'busy' in e.answer)) {
      dispatch(e);
      return;
    }
    // The trace cache stays outside the model — a bounded ring with its own
    // eviction, which render reads directly — so replayed frames are appended
    // here rather than by a transition.
    // What an append pushes off the front is handed back to the connection,
    // whose marker has to go on counting it.
    if (e.kind === 'history') for (const f of e.frames) conn.noteEvicted(f.channel, cache.append(f));
    const { state: next, effects } = apply(appState, e);
    // Four events' renders are conditional, and it was so before this became
    // one `apply` call: a late listing cannot reopen a browser the user has
    // closed, and the explorer's three answers cannot reopen an explorer they
    // have left or land on a session that is not the one they are in — so each
    // hands the same state back by reference and nothing is redrawn. Named
    // explicitly rather than left to `next !== appState` alone, because
    // reference identity is not the rule — `launch` for a nonce this device
    // does not recognize also returns its argument unchanged, and it still
    // redrew before, so a bare identity check would silently drop that render
    // and any future arm's.
    const quiet = e.kind === 'listing' || e.kind === 'file-listing'
      || e.kind === 'file-window' || e.kind === 'read-unanswered'
      || e.kind === 'found-transcript' || e.kind === 'found-transcript-unanswered';
    const changed = next !== appState;
    appState = next;
    // Before the render, so a screen that is about to be handed off is never
    // drawn: the operator taps a PDF and arrives in a viewer, not in a frame
    // that flickers on its way out.
    // Renders and navigates when it succeeds, so `changed` — computed above,
    // before that — cannot be what decides the render below.
    const handedOff = handOffDocument();
    for (const f of effects) perform(f);
    // An answer that decided its candidates frees the resident for the next
    // batch, asked once the cache has learned this one.
    if (e.kind === 'resolve-paths') resolveNextPaths(e.modelId);
    // Frames coalesce into one paint of the newest accumulated state, and a
    // heartbeat frame draws nothing at all: there is no `else` on this path.
    // Anything that redraws on a timer destroys what the user is typing and
    // dismisses the iOS keyboard. Everything that is not a frame renders
    // synchronously.
    // A marker moved by the cache dropping a record arrives with every live
    // record once a busy session has filled the cache, so it is coalesced the
    // way the record itself is.
    if (e.kind === 'frame' || (e.kind === 'gap' && e.evicted)) {
      if (e.kind === 'gap' || frameAffectsView(e.frame)) scheduleRerender();
    }
    else if (!quiet || changed || handedOff) rerender();
  });

  // A return to the page reopens an app on screen, keeping its screen: the
  // app may have been stopped while the phone was pocketed, and the answer's
  // `started` decides whether the frame reloads. Through the model, never a
  // send of its own, so the nonce is recorded like any other open's.
  //
  // Only while the link is up. A phone pocketed long enough for the socket to
  // drop is back on the page before the link is, and the reopen then belongs
  // to the link's return (the `status` arm in `app-model.ts`), which sends it
  // once the link can carry it.
  const onVisible = (): void => {
    if (document.visibilityState === 'visible' && appState.deploy.installedPending !== null) rerender();
    if (document.visibilityState !== 'visible' || !appState.navigation.app) return;
    const down = appState.link.connState === 'connecting' || appState.link.connState === 'reconnecting'
      || appState.link.connState === 'unpaired';
    if (down) return;
    const t = reopenApp(appState.navigation);
    appState = { ...appState, navigation: t.state };
    for (const eff of t.effects) perform(eff);
    rerender();
  };
  document.addEventListener('visibilitychange', onVisible);

  await conn.resume(state);
  conn.subscribe('control', 'live');
  // The deploy overlay's own channel, `after_seq: 0, tail: 0` — answered from
  // `tunneld`'s ring rather than from `tunel-cp`'s trace store, which the
  // deploy loop never reaches (`Conn.subscribe`'s own doc comment on
  // `'backlog'`). Subscribed unconditionally at startup, the same as
  // `control`, and not from a per-screen effect: the card is drawn over the
  // session list whichever screen the app opens on, so it has to be known
  // before any screen decides what to draw.
  conn.subscribe('update', 'backlog');
  // Awaited into a binding *before* the object literal, never inside it. A
  // literal evaluates its properties in order, so `...appState` there would
  // snapshot all ten slices and then suspend for as long as registering a
  // service worker, reading an existing subscription, fetching the VAPID key
  // and subscribing take — hundreds of milliseconds to seconds on a real
  // phone. `control` was subscribed live one line above, so the first `models`
  // snapshot and `notify_state` frame land inside exactly that window, and the
  // stale spread would overwrite them: an empty session list that never fills,
  // because the activity map is published only when it changes.
  const pushed = await perform({ kind: 'subscribe-push' });
  appState = { ...appState, alerts: pushResult(appState.alerts, pushed) };
  rerender();

  // Whether this device already holds a wrapped deploy key — read
  // independently of the render above, deliberately *not* awaited before
  // `run()` returns: an IndexedDB read is local and usually fast, but there
  // is no reason to let it gate the very first paint or this function's own
  // completion, and `run()` returning is a promise several existing test
  // harnesses key their own timer mode off. The header simply shows "no key
  // yet" (the initial state's own default) for the brief window before this
  // settles, and redraws once it does — the same class of harmless startup
  // transient `pushed` above already accepts.
  //
  // A key stored with its public half also carries how far its setup got, so
  // a reload lands on the same step: a key the server never echoed is offered
  // for sending again, and an echoed key whose fingerprint the operator has
  // not finished typing shows that fingerprint again. A key stored by an
  // older build carries neither and reads as set up, as it did before.
  void loadDeployKey().then((wrapped) => {
    // A read that settles after `stop()` belongs to an app that is gone: its
    // document may be gone with it.
    if (stopped) return;
    const stored = wrapped === null ? null : wrapped.public_hex === undefined ? {} : {
      public_hex: wrapped.public_hex, fingerprint: deployFingerprintOfHex(wrapped.public_hex),
      ...(wrapped.sent !== undefined ? { sent: wrapped.sent } : {}),
      ...(wrapped.done !== undefined ? { done: wrapped.done } : {}),
    };
    appState = { ...appState, deploy: deployKeyRestored(appState.deploy, stored) };
    rerender();
  });

  if (firstRead === null) {
    void readDisplayPrefs().then((p) => {
      if (stopped) return;
      displayPrefsLastRead = p;
      if (displayPrefsChosen) return;
      displayPrefs = p;
      rerender();
    });
  }

  return {
    stop: () => {
      stopped = true;
      for (const t of installedTimers) clearTimeout(t);
      if (limitsTick) { clearTimeout(limitsTick); limitsTick = null; }
      document.removeEventListener('visibilitychange', onVisible);
      // Its refresh timer would otherwise outlive the app that owned it.
      found?.close();
      found = null;
      dispatch({ kind: 'found-closed' });
      dictation.dispose();
      conn.dispose();
    },
  };
}

/** Establishes the device-level push transport. Per-session notify state
 *  ordinarily selects which sessions may send alerts, while trace-store
 *  failure is server-wide and reaches every subscribed device. Failure is
 *  returned as `false` for the caller to render as unavailable capability. */
async function subscribePush(conn: Conn): Promise<boolean> {
  if (!('serviceWorker' in navigator) || !('PushManager' in window)) return false;
  try {
    const reg = await navigator.serviceWorker.register('/sw.js', { type: 'module' });
    const existing = await reg.pushManager.getSubscription();
    const sub = existing ?? await reg.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: await vapidKey() });
    conn.setPushSubscription(JSON.stringify(sub));
    return true;
  } catch {
    return false;
  }
}

async function vapidKey(): Promise<Uint8Array> {
  // Fetch and base64url-decode the provisioned public VAPID key.
  const b64u = (await (await fetch('/vapid-pub.txt')).text()).trim();
  const b64 = b64u.replace(/-/g, '+').replace(/_/g, '/') + '==='.slice((b64u.length + 3) % 4);
  return Uint8Array.from(atob(b64), (c) => c.charCodeAt(0));
}

// Own import-time startup as an exported promise so direct consumers can await
// pending DOM and IndexedDB work before tearing down their environment.
export const initialStartup = main();

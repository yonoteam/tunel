import type { ConnEvent } from '../connection/conn.js';
import type { AppState, Effect, LeaveTarget, NavigationState, Origin, Transition } from './types.js';
import type { PreparedSave } from './editor-save.js';
import { launchOutcome, type LaunchEvent } from './launch-outcome.js';
import { initialLink, status as linkStatus, heartbeatLost, heartbeatOk } from './link.js';
import { initialErrors, raise as raiseError, clear as clearError } from './errors.js';
import { initialActivity, applySnapshot, setNotice, clearNotice } from './activity.js';
import {
  initialNavigation, openSession, closeRemovedConversation, back as navBack, openBrowser, listing, browseError, browseNotice,
  openSpawnedPane, openSpawnedChild, showConversationPane, reconcileSpawnedNavigation, openFound,
  fileListing, fileWindow, readUnanswered, filesError, readWindow, readJump, readReleased,
  previewReady, previewRefused, previewUnanswered, pdfFailed, previewOwnsRead, previewRead, fileBack,
  editorOwnsRead, editorListing, editorWindow, askedPath, editorReadUnanswered, editorLoading, editorRetry, editorHashed, editorDirty,
  editorResolved, editorResolveFailed, leaveEditor, resolveConflict, showRendered, fileWrite, openFile,
  type EditedReport,
  reopenApp, appReady, appRefused, appBoundaryRefused, appUnanswered, appOpenSent,
  openSettings, closeSettings,
} from './navigation.js';
import { initialTrace, noteHarnessModel, foldProjection } from './trace.js';
import { initialChat, ack as ackChat, receiptOverdue, forgotten as chatForgotten } from './chat.js';
import {
  compactEvent, harnessModelEvent, initialLifecycle, stopEvent, resumeEvent, retireSuccessfulResumes,
  nativeCancellationEvent, launchRequested, launchSettled,
} from './lifecycle.js';
import { reportedHarnessModel } from './harness-model.js';
import { directChildren, groupWorkspaces, unidentifiedOwnerOf } from './workspaces.js';
import { initialApprovals, decided as approvalDecided } from './approvals.js';
import {
  initialRemoval, forgetEvent, retireIfGone, onLinkLost, retireFeedback, canRemoveConversation,
  confirm as confirmForget, requestForget,
} from './removal.js';
import { initialAlerts, applyNotifyState } from './alerts.js';
import { initialRefusals, isRefusalFrame, noteRefusal, refusalLine, refusalSentence } from './refusals.js';
import {
  initialDeploy, cardReceived, resultReceived, fingerprintReceived, enrollUnanswered, KEY_MISMATCH,
  KEY_NOT_CREATED, ENROLL_FINGERPRINT_TIMEOUT_MS, enrollSubmitted, resendSubmitted, enrollCurrent,
  enrollExpired, enrollProgressed, enrollKeySaved, enrollSent, enrollUnsent, enrollFailed,
  deployDeclineFailed,
} from './deploy.js';
import { initialRoot, rootCardReceived, rootResultReceived, rootNotSent, rootUnanswered } from './root.js';
import {
  initialDevices, devicesListed, revokeAcked, revokeUnanswered, renameRefused, revokeAsked, devicesAskSent,
} from './devices.js';
import { initialLimits, limitsAnswered, limitsRefused, limitsUnanswered, limitsAskSent } from './limits.js';
import {
  initialBulkRemoval, leaveBulkSelection, reconcileBulkSelection,
  beginBulkRequest, settleBulkRequest, isBulkRemovalEligible, removalClosure,
} from './bulk-removal.js';
import {
  advanceTreeRemoval, cancelTreeRemoval, generationStillValid, revalidateTreeRemoval,
  treeRemovalRootsStillEligible, beginTreeRemoval, needsTreeRemoval, prepareTreeRemovalSend,
} from './tree-removal.js';
import {
  generationChanged, initialFinished, linkLost as finishedLinkLost, pageArrived, removed as finishedRemoved,
  retainUncertain, rowsById, rowsUnion, startIds, startWalk, timedOut as finishedTimedOut,
  topLevelGone, topLevelId, type FinishedAsk,
} from './finished.js';
import { launchModelsAsked, launchModelsSettled } from './launch-models.js';
import {
  initialPathLinks, pathRequested, pathAnswered, pathUnsent, isFileRequest, fileResolved, fileUnsent,
  fileResolveWanted, fileResolveAsked, fileResolveForget, fileResolveClosed,
} from './path-links.js';
import type { FilePathRequest } from './path-links.js';
import {
  foundAskOpened, foundAsked, foundAnswered, foundUnanswered,
} from './found-follow.js';
import type { FoundCursorKind } from '../connection/conn.js';
import type { LaunchRow } from '../views/types.js';

/** Route UI events spanning several state slices through this module
 * so all cross-slice rules have one owner. Single-slice handlers call their
 * owner directly. Wire events alone cannot express UI-originated changes. */
export type UiEvent =
  | { kind: 'ui-open-session'; modelId: string }
  | { kind: 'ui-open-spawned-pane'; ownerId: string }
  | { kind: 'ui-open-spawned-child'; parentId: string; childId: string }
  | { kind: 'ui-list-finished-children'; parentId: string; topId: string; after?: string }
  | { kind: 'ui-open-found'; ownerId: string; foundId: string }
  | { kind: 'ui-show-conversation-pane'; ownerId: string }
  | { kind: 'ui-open-browser' }
  | { kind: 'ui-back' }
  // With a file shown in the editor, Back carries the editor's report.
  | { kind: 'ui-file-back'; edited?: EditedReport }
  // The editor. Every way out of a shown editor carries the editor's
  // report, read synchronously at the moment of leaving.
  | { kind: 'ui-open-file'; modelId: string; path: string; from: Origin; screen: string; size?: number; edited?: EditedReport }
  | { kind: 'ui-editor-dirty'; dirty: boolean }
  | { kind: 'ui-leave-editor'; to: LeaveTarget; edited?: EditedReport }
  | { kind: 'ui-resolve-conflict'; choice: 'mine' | 'disk' | 'compare'; resend?: PreparedSave }
  | { kind: 'ui-show-rendered'; on: boolean; edited?: EditedReport }
  | { kind: 'ui-editor-retry' }
  // The in-app PDF viewer could not fetch or draw the document behind this
  // preview token.
  | { kind: 'ui-pdf-failed'; token: string }
  // Link candidates of the open file, asked through the chat's scheduler.
  | { kind: 'ui-file-resolve-wanted'; modelId: string; path: string; candidates: readonly string[] }

  // A resident id opens the removal sheet. A null payload closes it.
  | { kind: 'ui-confirm-forget'; modelId: string | null }
  // The connection tracks single-forget requests outside the model.
  // The shell passes `forgetPending` to prevent signing another request.
  | { kind: 'ui-forget'; modelId: string; forgetPending: boolean }
  // Use the typed or predicted name in launch refusals. Null means
  // neither is available.
  | { kind: 'ui-launch'; nonce: string; name: string | null }
  // Keep the reader operations together despite both touching only
  // `navigation`. A `read-window` answer must abut the current span. A
  // `read-jump` clears the span first or its non-adjacent answer would be
  // discarded and the rail would not move.
  | { kind: 'read-window'; modelId: string; path: string; offset: number }
  | { kind: 'read-jump'; modelId: string; path: string; offset: number }
  // Request devices and limits on every Settings open because neither
  // answer is persisted. Closing clears requests deferred while disconnected.
  | { kind: 'ui-open-settings' }
  | { kind: 'ui-close-settings' }

  | { kind: 'ui-check-limits' }
  // PIN submission and stored-key resend each start an attempt.
  // Reject either while another attempt is in flight.
  | { kind: 'ui-deploy-enroll' }
  | { kind: 'ui-deploy-resend' };
/** These events report shell effect outcomes that the connection does not track,
 * including app-owned deadlines. */
export type RequestEvent =

  | { kind: 'chat-receipt-overdue'; nonce: string }
  // A null nonce means the launch-model request could not be sent
  // without a live link.
  | { kind: 'launch-models-asked'; row: LaunchRow; nonce: string | null }
  // Record the drawn-message cache’s batch before sending under
  // the shell-generated nonce.
  | { kind: 'path-request'; modelId: string; nonce: string; candidates: readonly string[];
      messages: ReadonlyMap<number, readonly string[]> }

  // The request was not sent because the link was down or the send failed.
  | { kind: 'path-request-unsent'; nonce: string }
  // The shell sends the resident's oldest queued file batch under `nonce`.
  | { kind: 'file-path-request'; modelId: string; nonce: string }
  // The shell hashed the editor's loaded text once it was complete.
  | { kind: 'editor-hashed'; modelId: string; path: string; sha256: string }
  // Reset request state on open or reopen so earlier answers cannot apply.
  | { kind: 'found-opened'; foundId: string }

  | { kind: 'found-closed' }
  // A null nonce means no found-transcript request was sent.
  | { kind: 'found-asked'; foundId: string; cursorKind: FoundCursorKind; nonce: string | null }
  // Apply enrolment outcomes only to their current, in-flight attempt.
  | { kind: 'enroll-progress'; attempt: number; fraction: number }
  // Send only after the wrapped key has been saved.
  | { kind: 'enroll-key-saved'; attempt: number; publicHex: string; fingerprint: string }

  // Key generation, PIN wrapping or saving failed before sending.
  | { kind: 'enroll-key-failed'; attempt: number }

  | { kind: 'enroll-sent'; attempt: number; nonce: string }

  // Sending the enrolment failed, including when the link was down.
  | { kind: 'enroll-unsent'; attempt: number }

  // No fingerprint echo arrived within `ENROLL_FINGERPRINT_TIMEOUT_MS`.
  | { kind: 'enroll-expired'; attempt: number }

  | { kind: 'devices-ask-sent'; sent: boolean }
  | { kind: 'limits-ask-sent'; sent: boolean }
  // Record revoke sends synchronously so the row is pending before
  // another slide is possible.
  | { kind: 'revoke-sent'; deviceId: string; nonce: string }
  // Match app answers only to the screen’s newest sent nonce.
  | { kind: 'app-open-sent'; screen: string; nonce: string };
export type AppEvent = ConnEvent | UiEvent | RequestEvent;

/** Apply an editor transition. A leave that lands in another session
 * clears what opening a session clears. A file opened afresh asks its link
 * candidates afresh. */
function editorStep(s: AppState, t: Transition<NavigationState>): Transition<AppState> {
  if (t.state === s.navigation) return { state: s, effects: t.effects };
  const before = s.navigation.editor;
  const after = t.state.editor;
  const fresh = after !== undefined && after !== before && after.bytes === 0 && !after.complete
    && after.resolved === undefined;
  const pathLinks = fresh ? fileResolveForget(s.pathLinks, after.modelId, after.path) : s.pathLinks;
  const switched = t.state.openModel !== s.navigation.openModel;
  return {
    state: {
      ...s, navigation: t.state, pathLinks,
      ...(switched ? {
        removal: retireFeedback(s.removal), bulkRemoval: leaveBulkSelection(s.bulkRemoval),
      } : {}),
    },
    effects: t.effects,
  };
}

function projectionOwnerIds(trace: AppState['trace']): ReadonlySet<string> {
  return trace.unidentifiedOwners;
}

export const initialState: AppState = {
  link: initialLink,
  errors: initialErrors,
  activity: initialActivity,
  finished: initialFinished,
  navigation: initialNavigation,
  trace: initialTrace,
  chat: initialChat,
  lifecycle: initialLifecycle,
  approvals: initialApprovals,
  removal: initialRemoval,
  alerts: initialAlerts,
  refusals: initialRefusals,
  deploy: initialDeploy,
  root: initialRoot,
  devices: initialDevices,
  bulkRemoval: initialBulkRemoval,
  limits: initialLimits,
  pendingBulkRemovalIds: new Map(),
  pendingHeaderRemovalIds: new Map(),
  launchModels: null,
  pathLinks: initialPathLinks,
  foundAsk: null,
};

/** The model retains pending tree and bulk-removal ids until answer or deadline,
 * across screen changes. A reopened sheet or second tap must not sign
 * a duplicate removal for a resident already being removed. */
export function removalPending(s: AppState, modelId: string): boolean {
  for (const ids of s.pendingHeaderRemovalIds.values()) if (ids.includes(modelId)) return true;
  for (const ids of s.pendingBulkRemovalIds.values()) if (ids.includes(modelId)) return true;
  return false;
}

function allRows(s: AppState) {
  return rowsUnion(s.activity.models, s.finished);
}

function askEffects(asks: readonly FinishedAsk[]): Effect[] {
  return asks.map((ask) => ask.kind === 'list'
    ? { kind: 'send-finished-list' as const, parentId: ask.parentId, topId: ask.topId,
        ...(ask.after !== undefined ? { after: ask.after } : {}) }
    : { kind: 'send-finished-ids' as const, topId: ask.topId, ids: ask.ids });
}

function idsAsk(
  finished: AppState['finished'], topId: string, ids: readonly string[],
): Effect[] {
  const needed = ids.filter((id) => ![...finished.requests.values()].some((request) =>
    request.kind === 'ids' && request.topId === topId && request.ids.includes(id)));
  return needed.length === 0 ? [] : [{ kind: 'send-finished-ids', topId, ids: needed }];
}

/** Close only the sheet whose tree ended. Preserve sheets for other
 * residents and sheets that had no tree. */
function sheetAfterTree(
  before: AppState['removal']['tree'], after: AppState['removal']['tree'], confirming: string | null,
): string | null {
  if (after.tree !== undefined || confirming === null) return confirming;
  return before.tree?.roots.includes(confirming) === true ? null : confirming;
}

/** Either a lookup or a map can announce the new generation first. The
 * second observation is already current and cannot initiate the refresh. */
function onFinishedGeneration(
  s: AppState, topId: string, beforeRows: ReturnType<typeof allRows>, effects: Effect[],
): AppState {
  const generation = s.finished.generations.get(topId)!;
  const tree = generationStillValid(s.removal.tree, topId, generation);
  const bulkRemoval = generationStillValid(s.bulkRemoval, topId, generation);
  const parentId = s.navigation.openModel;
  if (s.navigation.conversationPane === 'spawned' && parentId !== null
    && topLevelId(beforeRows, parentId) === topId
    && (s.finished.rows.has(parentId) || s.activity.models.some((row) => row.id === parentId))) {
    effects.push({ kind: 'send-finished-list', parentId, topId });
  }
  return { ...s, bulkRemoval, removal: { ...s.removal, tree,
    confirming: sheetAfterTree(s.removal.tree, tree, s.removal.confirming) } };
}

function knownRemovalTops(s: AppState, ids: readonly string[]): string[] {
  const rows = allRows(s);
  return [...new Set(ids.map((id) => topLevelId(rows, id))
    .filter((id): id is string => id !== undefined))];
}

/** The function retains open-route rows missing from the activity map as `unknown`,
 * then requests them by id. This exception to discarding fetched rows
 * preserves Back ancestry without asserting their lifecycle state. */
function retainOpenRoute(
  s: AppState, finished: AppState['finished'], sourceRows: readonly import('./types.js').ActivityRow[],
): { finished: AppState['finished']; effects: Effect[] } {
  const open = s.navigation.openModel;
  if (open === null) return { finished, effects: [] };
  const mapIds = new Set(s.activity.models.map((row) => row.id));
  // An acknowledged `forgotten` result overrides stale route rows.
  // The following map confirms removal and must not trigger retention or refetch.
  const forgotten = s.removal.forget?.state === 'acknowledged'
    && s.removal.forget.result === 'forgotten' ? s.removal.forget.modelId : undefined;
  const wanted = [...s.navigation.spawnedStack, open]
    .filter((id) => !mapIds.has(id) && id !== forgotten);
  if (wanted.length === 0) return { finished, effects: [] };
  const topId = topLevelId(sourceRows, open)
    ?? finished.topById.get(open)
    ?? s.navigation.spawnedStack[0]
    ?? open;
  const currentTop = new Set(s.activity.models
    .filter((row) => row.parent_id === undefined).map((row) => row.id));
  if (!currentTop.has(topId)) return { finished, effects: [] };
  const retained = retainUncertain(finished, sourceRows, wanted, topId);
  const held = wanted.filter((id) => retained.rows.has(id));
  return {
    finished: retained,
    effects: idsAsk(retained, topId, held),
  };
}

/** The launch handler updates `activity`, `navigation`, `trace` and
 * `lifecycle`: it updates feedback, opens the route, clears its old gap and settles
 * the nonce. Use this path for synchronous pending and terminal events. */
function applyLaunch(s: AppState, e: LaunchEvent): Transition<AppState> {
  const action = launchOutcome({
    browsing: s.navigation.browsing !== null,
    pendingNonce: s.lifecycle.pendingLaunchNonce,
    pendingName: s.lifecycle.pendingLaunchName,
  }, e);
  const effects: Effect[] = [];
  let n = s;
  if (action.clearsNotice) n = { ...n, activity: clearNotice(n.activity).state };
  // Replace the previous attempt’s browse feedback with progress.
  // Success navigates away, so no separate clearing is needed.
  if (action.progress !== undefined) {
    n = { ...n, navigation: browseNotice(n.navigation, action.progress, undefined, 'progress').state };
  }
  if (action.notice !== undefined) {
    const { text, detail } = action.notice;
    n = { ...n, activity: setNotice(n.activity, detail === undefined ? { text, key: e.nonce } : { text, key: e.nonce, detail }).state };
  }
  if (action.openModel) {
    // Trace frames can precede the launch acknowledgement. Subscribe
    // from the beginning when `openSession` opens the new resident.
    const t = openSession(n.navigation, action.openModel);
    n = { ...n, navigation: t.state };
    effects.push(...t.effects);
  } else if (action.notice !== undefined) {
    // Show launch feedback on the browser too if it remains open.
    // The `browseNotice` transition ignores a closed browser.
    n = { ...n, navigation: browseNotice(n.navigation, action.notice.text, action.notice.detail, 'refusal').state };
  }

  if (action.terminal) n = { ...n, lifecycle: launchSettled(n.lifecycle) };
  return { state: n, effects };
}

/** Activity, notification and refusal parsing share the visible error
 * flag. Any invalid body raises it and any valid body clears it. Reuse the
 * parser’s `report-error` message rather than reparse or reconstruct it. */
function snapshotError(
  s: AppState, snap: { ok: boolean; effects: Effect[] }, fallback: string,
): Transition<AppState> {
  const reported = snap.effects.find(
    (eff): eff is Extract<Effect, { kind: 'report-error' }> => eff.kind === 'report-error')?.message;
  const t = snap.ok ? clearError(s.errors) : raiseError(s.errors, reported ?? fallback);
  return { state: { ...s, errors: t.state }, effects: t.effects };
}

/** Keep cross-slice event routing and rules in this module.
 * Other model modules change only their own slice. */
export function apply(s: AppState, e: AppEvent, removedEditor?: EditedReport): Transition<AppState> {
  const t = applyEvent(s, e, removedEditor);
  // Whatever closed the open file, its queued link batches go with it.
  const before = s.navigation.editor;
  const after = t.state.navigation.editor;
  if (!before || (after && after.modelId === before.modelId && after.path === before.path)) return t;
  const pathLinks = fileResolveClosed(t.state.pathLinks, before.modelId, before.path);
  return pathLinks === t.state.pathLinks ? t : { state: { ...t.state, pathLinks }, effects: t.effects };
}

function applyEvent(s: AppState, e: AppEvent, removedEditor?: EditedReport): Transition<AppState> {
  switch (e.kind) {
    case 'chat-receipt-overdue':
      return { state: { ...s, chat: receiptOverdue(s.chat, e.nonce) }, effects: [] };
    case 'status': {
      // Disarm irreversible confirmations on either connection loss or
      // `heartbeat-lost`. Reconnect must require a new user action.
      const link = linkStatus(s.link, e.state);
      const lost = s.link.connState === 'live' && e.state !== 'live' ? onLinkLost(s.removal) : null;
      const connectionLost = s.link.connState === 'live' && e.state !== 'live';
      const beforeRows = allRows(s);
      let finished = connectionLost ? finishedLinkLost(s.finished) : s.finished;
      const retained = connectionLost ? retainOpenRoute(s, finished, beforeRows) : null;
      if (retained) finished = retained.finished;
      // Reopen the visible app after reconnect because it may have stopped
      // during the outage. Keep the screen identity and use the answer to
      // decide whether the frame reloads.
      const back = s.link.connState !== 'live' && e.state === 'live' && s.navigation.app
        ? reopenApp(s.navigation) : null;
      const reconnectAsks: Effect[] = [];
      // Retry requests deferred by a lost link only while Settings is open.
      let devices = s.devices;
      let limits = s.limits;
      if (e.state === 'live') {
        if (s.navigation.settings) {
          if (s.devices.owed) reconnectAsks.push({ kind: 'send-list-devices' });
          if (s.limits.owed) reconnectAsks.push({ kind: 'send-usage-limits' });
        } else {
          if (s.devices.owed) devices = { ...s.devices, owed: false };
          if (s.limits.owed) limits = { ...s.limits, owed: false };
        }
      }
      if (s.link.connState !== 'live' && e.state === 'live') {
        const byTop = new Map<string, string[]>();
        for (const id of finished.uncertain) {
          const top = finished.topById.get(id) ?? id;
          byTop.set(top, [...(byTop.get(top) ?? []), id]);
        }
        for (const [topId, ids] of byTop) reconnectAsks.push(...idsAsk(finished, topId, ids));
      }
      return {
        state: {
          ...s, link: link.state, removal: lost ? lost.state : s.removal,
          bulkRemoval: connectionLost ? cancelTreeRemoval(s.bulkRemoval).state : s.bulkRemoval,
          navigation: back ? back.state : s.navigation, finished, devices, limits,
        },
        effects: [...link.effects, ...(lost?.effects ?? []), ...(back?.effects ?? []),
          ...reconnectAsks],
      };
    }
    case 'heartbeat-lost': {
      const link = heartbeatLost(s.link);
      const lost = onLinkLost(s.removal);
      const retained = retainOpenRoute(s, finishedLinkLost(s.finished), allRows(s));
      return {
        state: { ...s, link: link.state, removal: lost.state, finished: retained.finished,
          bulkRemoval: cancelTreeRemoval(s.bulkRemoval).state },
        effects: [...link.effects, ...lost.effects],
      };
    }
    case 'heartbeat-ok': {
      const t = heartbeatOk(s.link);
      const byTop = new Map<string, string[]>();
      for (const id of s.finished.uncertain) {
        const top = s.finished.topById.get(id) ?? id;
        byTop.set(top, [...(byTop.get(top) ?? []), id]);
      }
      const asks: Effect[] = [];
      for (const [topId, ids] of byTop) asks.push(...idsAsk(s.finished, topId, ids));
      return { state: { ...s, link: t.state }, effects: [...t.effects, ...asks] };
    }
    case 'frame': {
      const f = e.frame;
      // Apply live and replayed chat acknowledgements through one owner.
      // Capture harness-model reports on either path.
      const projection = foldProjection(s.trace, {
        channel: f.channel, revision: f.seq, type: f.type, body: f.body,
      });
      let n: AppState = { ...s, chat: ackChat(s.chat, f), trace: noteHarnessModel(projection, f.channel, f.body) };
      const effects: Effect[] = [];
      if (f.channel === 'control' && f.type === 'models') {
        const beforeRows = allRows(n);
        const snap = applySnapshot(n.activity, f.body);
        n = { ...n, activity: snap.state };
        if (snap.ok) {
          let finished = n.finished;
          const currentTop = new Set(n.activity.models.filter((row) => row.parent_id === undefined)
            .map((row) => row.id));
          const trackedTop = new Set([
            ...finished.generations.keys(),
            ...finished.topById.values(),
            ...[...finished.walks.values()].map((walk) => walk.topId),
            ...[...finished.requests.values()].map((request) => request.topId),
          ]);
          for (const topId of trackedTop) {
            if (!currentTop.has(topId)) finished = topLevelGone(finished, topId);
          }
          const changedTop = new Set<string>();
          for (const row of n.activity.models) {
            if (row.parent_id !== undefined) continue;
            const generation = row.finishedGeneration ?? '';
            const previous = finished.generations.get(row.id);
            finished = generationChanged(finished, row.id, generation);
            if (previous !== undefined && previous !== generation) changedTop.add(row.id);
          }
          const retained = retainOpenRoute(n, finished, beforeRows);
          n = { ...n, finished: retained.finished };
          effects.push(...retained.effects);
          for (const topId of changedTop) {
            n = onFinishedGeneration(n, topId, beforeRows, effects);
          }
          const rows = allRows(n);
          n = { ...n, navigation: reconcileSpawnedNavigation(
            n.navigation, rows, projectionOwnerIds(n.trace),
          ) };
          n = { ...n, lifecycle: retireSuccessfulResumes(n.lifecycle) };
          n = { ...n, bulkRemoval: reconcileBulkSelection(n.bulkRemoval, rows) };
          const headerTree = revalidateTreeRemoval(
            n.removal.tree, rows, (root, all) => canRemoveConversation(root, all),
          ).state;
          const landingTree = revalidateTreeRemoval(
            n.bulkRemoval, rows,
            (root, all) => n.bulkRemoval.scope !== undefined
              && isBulkRemovalEligible(root, n.bulkRemoval.scope, all),
          ).state;
          n = { ...n,
            removal: { ...n.removal, tree: headerTree,
              confirming: sheetAfterTree(n.removal.tree, headerTree, n.removal.confirming) },
            bulkRemoval: landingTree,
          };
        }
        // Keep removal feedback through the delay between acknowledgement
        // and activity-map removal. Clear it when the authoritative row disappears.
        if (snap.ok) n = { ...n, removal: retireIfGone(n.removal, allRows(n)) };
        const flag = snapshotError(n, snap, 'the resident list could not be read');
        n = flag.state; effects.push(...flag.effects);
      }
      // Apply notification snapshots only live: their sequence cannot
      // establish whether a replayed copy is current.
      if (f.channel === 'control' && f.type === 'notify_state') {
        const snap = applyNotifyState(n.alerts, f.body);
        n = { ...n, alerts: snap.state };
        const flag = snapshotError(n, snap, 'this device’s alerts could not be read');
        n = flag.state; effects.push(...flag.effects);
      }
      // Commands without a session trace publish refusals on `control`.
      // Malformed launches name no session, and refusing a sender-chosen id must
      // not create a trace. The channel check in `isRefusalFrame` prevents
      // drawing trace-channel refusals again on the landing.
      //
      // Collect only live refusals so reconnect replay cannot report the same
      // refusal as new. A refused `root_response` with a pending root card is
      // reported on that card to the sending device. Suppress the duplicate
      // landing message while the card is held.
      const rootCardWaiting = n.root.card !== null && n.root.result === null;
      if (isRefusalFrame(f) && !(rootCardWaiting
        && (f.body as { command?: unknown } | null)?.command === 'root_response')) {
        const noted = noteRefusal(n.refusals, f.body, f.ts);
        n = { ...n, refusals: noted.state };
        const flag = snapshotError(n, noted, 'a refused command could not be read');
        n = flag.state; effects.push(...flag.effects);
        // End the limits wait only on a reason this build has a sentence
        // for, and say it in the same words as the landing's refusal line.
        const { command, because } = (f.body ?? {}) as { command?: unknown; because?: unknown };
        const known = typeof because === 'string' && refusalSentence(because) !== undefined;
        if (noted.ok && command === 'usage_limits' && known) {
          const t = limitsRefused(n.limits, refusalLine('usage_limits', because));
          n = { ...n, limits: t.state }; effects.push(...t.effects);
        }
      }
      // Apply deploy frames from `update` regardless of the open screen.
      // The overlay appears on the landing, so retain a build received while a
      // conversation is open for the next landing visit.
      if (f.channel === 'update' && f.type === 'deploy_card') {
        const snap = cardReceived(n.deploy, f.body);
        n = { ...n, deploy: snap.state };
        effects.push(...snap.effects);
      }
      if (f.channel === 'update' && f.type === 'deploy_result') {
        const snap = resultReceived(n.deploy, f.body);
        n = { ...n, deploy: snap.state };
        effects.push(...snap.effects);
      }
      // Retain root frames on every screen, then display them on the landing.
      if (f.channel === 'update' && f.type === 'root_card') {
        const snap = rootCardReceived(n.root, f.body);
        n = { ...n, root: snap.state };
        effects.push(...snap.effects);
      }
      if (f.channel === 'update' && f.type === 'root_result') {
        const snap = rootResultReceived(n.root, f.body);
        n = { ...n, root: snap.state };
        effects.push(...snap.effects);
      }
      return { state: n, effects };
    }
    case 'deploy-fingerprint': {
      const deploy = fingerprintReceived(s.deploy, e.fingerprint, e.nonce);
      const echoed = s.deploy.keyStage !== 'unconfirmed' && deploy.keyStage === 'unconfirmed'
        && deploy.keyPublicHex !== null;
      const mismatched = deploy.enrollError === KEY_MISMATCH && s.deploy.enrollError !== KEY_MISMATCH
        && s.deploy.keyPublicHex !== null;
      return {
        state: { ...s, deploy },
        effects: echoed ? [{ kind: 'mark-deploy-key-sent', publicHex: deploy.keyPublicHex! }]
          : mismatched ? [{ kind: 'forget-deploy-key', publicHex: s.deploy.keyPublicHex! }] : [],
      };
    }
    case 'deploy-enroll-unanswered':
      return { state: { ...s, deploy: enrollUnanswered(s.deploy, e.nonce) }, effects: [] };
    case 'deploy-decline-answer': {
      // A cancelled stage ends with the updater's `withdrawn`, which every
      // device applies; until then the card waits. A refused or unanswered
      // decline resets the slider and the card continues, with no new line.
      if (e.result === 'cancelled' || s.deploy.declining !== e.requestId) return { state: s, effects: [] };
      return { state: { ...s, deploy: deployDeclineFailed(s.deploy) }, effects: [] };
    }
    case 'ui-deploy-enroll': {
      const deploy = enrollSubmitted(s.deploy);
      return { state: deploy === s.deploy ? s : { ...s, deploy }, effects: [] };
    }
    case 'ui-deploy-resend': {
      const deploy = resendSubmitted(s.deploy);
      if (deploy === s.deploy) return { state: s, effects: [] };
      return {
        state: { ...s, deploy },
        effects: [{ kind: 'send-deploy-enroll', attempt: deploy.enrollAttempt, publicHex: deploy.keyPublicHex! }],
      };
    }
    case 'enroll-progress':
      if (!enrollCurrent(s.deploy, e.attempt)) return { state: s, effects: [] };
      return { state: { ...s, deploy: enrollProgressed(s.deploy, e.fraction) }, effects: [] };
    case 'enroll-key-saved':
      if (!enrollCurrent(s.deploy, e.attempt)) return { state: s, effects: [] };
      return {
        state: { ...s, deploy: enrollKeySaved(s.deploy, { publicHex: e.publicHex, fingerprint: e.fingerprint }) },
        effects: [{ kind: 'send-deploy-enroll', attempt: e.attempt, publicHex: e.publicHex }],
      };
    case 'enroll-key-failed':
      if (!enrollCurrent(s.deploy, e.attempt)) return { state: s, effects: [] };
      return { state: { ...s, deploy: enrollFailed(s.deploy, KEY_NOT_CREATED) }, effects: [] };
    case 'enroll-sent':
      if (!enrollCurrent(s.deploy, e.attempt)) return { state: s, effects: [] };
      return {
        state: { ...s, deploy: enrollSent(s.deploy, e.nonce) },
        effects: [{ kind: 'expire-enroll', attempt: e.attempt, after_ms: ENROLL_FINGERPRINT_TIMEOUT_MS }],
      };
    case 'enroll-unsent':
      if (!enrollCurrent(s.deploy, e.attempt)) return { state: s, effects: [] };
      return { state: { ...s, deploy: enrollUnsent(s.deploy) }, effects: [] };
    case 'enroll-expired': {
      const deploy = enrollExpired(s.deploy, e.attempt);
      return { state: deploy === s.deploy ? s : { ...s, deploy }, effects: [] };
    }
    case 'root-not-sent':
      return { state: { ...s, root: rootNotSent(s.root, e.requestId, e.nonce) }, effects: [] };
    case 'root-unanswered':
      return { state: { ...s, root: rootUnanswered(s.root, e.requestId) }, effects: [] };
    case 'history': {
      // Apply replay-safe chat acknowledgements while snapshots remain live-only. The shell
      // appends history frames to the trace cache outside the model.
      let chat = s.chat;
      let trace = s.trace;
      for (const f of e.frames) {
        chat = ackChat(chat, f);
        trace = noteHarnessModel(foldProjection(trace, {
          channel: f.channel, revision: f.seq, type: f.type, body: f.body,
        }), f.channel, f.body);
      }
      return { state: { ...s, chat, trace }, effects: [] };
    }
    case 'history-ready': return { state: s, effects: [] };
    case 'stop':
      return { state: { ...s, lifecycle: stopEvent(s.lifecycle, e) }, effects: [] };
    case 'resume':
      return { state: { ...s, lifecycle: resumeEvent(s.lifecycle, e) }, effects: [] };
    case 'compact':
      return { state: { ...s, lifecycle: compactEvent(s.lifecycle, e) }, effects: [] };
    case 'harness-model': {
      // Capture the reported harness model from activity and trace at the
      // synchronous send event. Lifecycle uses this baseline to clear the arrow
      // on a later value change. Reading it at acknowledgement could capture
      // the already-changed model instead.
      const row = allRows(s).find((m) => m.id === e.modelId);
      const reported = reportedHarnessModel(row, s.trace.harnessModels, e.modelId);
      return {
        state: { ...s, lifecycle: harnessModelEvent(s.lifecycle, e, reported) },
        effects: [],
      };
    }
    case 'native-cancel': {
      const row = allRows(s).find((model) => model.id === e.modelId);
      const generation = row?.execution_kind === 'native' ? row.native_generation : undefined;
      return {
        state: { ...s, lifecycle: nativeCancellationEvent(s.lifecycle, e, generation) },
        effects: [],
      };
    }
    case 'approval':
      return { state: { ...s, approvals: approvalDecided(s.approvals, e) }, effects: [] };
    case 'forget': {
      // Clear the explorer location only after `acknowledged`/`forgotten`,
      // not on the request. A refusal removes nothing and must not reset the
      // operator’s location. Compose removal and explorer changes here because
      // they have separate owners.
      const gone = e.state === 'acknowledged' && e.result === 'forgotten';
      // Key removal dismissals by nonce so a later refusal for the same
      // resident remains visible.
      const leaving = gone && (s.navigation.openModel === e.modelId
        || s.navigation.spawnedStack.includes(e.modelId));
      const closed = leaving ? closeRemovedConversation(s.navigation, removedEditor)
        : { state: s.navigation, effects: [] };
      const outcome = forgetEvent(s.removal, e);
      const removal = leaving && outcome.forget?.modelId === e.modelId ? retireFeedback(outcome) : outcome;
      const finished = gone
        ? finishedRemoved(s.finished, [e.modelId], knownRemovalTops(s, [e.modelId]))
        : s.finished;
      return {
        state: { ...s, finished, chat: gone ? chatForgotten(s.chat, [e.modelId]) : s.chat,
          navigation: closed.state,
          removal: removal.forget ? { ...removal, forget: { ...removal.forget, nonce: e.nonce } } : removal },
        effects: [...closed.effects, ...(gone ? [{ kind: 'forget-explorer-location' as const, modelId: e.modelId }] : [])],
      };
    }
    case 'forget-many': {
      const sameIds = (left: ReadonlySet<string>, right: readonly string[]) =>
        left.size === right.length && right.every((id) => left.has(id));
      const eventIds = e.modelIds ?? (s.removal.tree.confirming
        ? [...s.removal.tree.selected] : [...s.bulkRemoval.selected]);
      const headerPending = e.state === 'pending' && s.removal.tree.confirming
        && sameIds(s.removal.tree.selected, eventIds);
      const landingPending = e.state === 'pending' && !headerPending && s.bulkRemoval.confirming
        && sameIds(s.bulkRemoval.selected, eventIds);
      const headerOutstanding = s.removal.tree.request;
      const landingOutstanding = s.bulkRemoval.request;
      let headerTree = e.state === 'pending'
        ? (headerPending ? beginBulkRequest(s.removal.tree, e.nonce) : s.removal.tree)
        : settleBulkRequest(s.removal.tree, e.nonce, e.state, e.results ?? []);
      const bulkRemoval = e.state === 'pending'
        ? (landingPending ? beginBulkRequest(s.bulkRemoval, e.nonce) : s.bulkRemoval)
        : settleBulkRequest(s.bulkRemoval, e.nonce, e.state, e.results ?? []);
      // A lost link discards the walk but retains the signed request’s roots
      // so its eventual outcome can still update the header sheet.
      const headerRoot = headerTree.tree?.roots[0] ?? headerOutstanding?.roots?.[0];
      const headerResult = e.state === 'acknowledged' && headerOutstanding?.nonce === e.nonce
        && headerRoot !== undefined
        ? e.results?.find((result) => result.model_id === headerRoot)?.result : undefined;
      if (e.state !== 'pending' && headerOutstanding?.nonce === e.nonce
        && headerResult !== 'forgotten') {
        headerTree = { ...headerTree, confirming: true };
      }
      const headerEvent = headerRoot !== undefined && (headerPending
          || headerOutstanding?.nonce === e.nonce)
        ? { kind: 'forget' as const, modelId: headerRoot, nonce: e.nonce, state: e.state,
            ...(headerResult !== undefined ? { result: headerResult } : {}) }
        : undefined;
      // Keep correlation across sheet changes. Show the outcome or close
      // a sheet only when no other resident’s confirmation is open.
      const otherSheet = s.removal.confirming !== null && s.removal.confirming !== headerRoot;
      const removal = headerEvent === undefined || otherSheet ? { ...s.removal, tree: headerTree }
        : forgetEvent({ ...s.removal, tree: headerTree }, headerEvent);
      const outstanding = landingOutstanding;
      const activeIds = outstanding?.nonce === e.nonce && outstanding.state === 'pending'
        ? outstanding.modelIds : undefined;
      const capturedIds = s.pendingBulkRemovalIds.get(e.nonce);
      const expected = new Set(activeIds ?? capturedIds ?? []);
      const correlated = expected.size > 0;
      const pendingBulkRemovalIds = new Map(s.pendingBulkRemovalIds);
      if (e.state === 'pending' && bulkRemoval.request?.nonce === e.nonce
        && bulkRemoval.request.state === 'pending') {
        pendingBulkRemovalIds.set(e.nonce, bulkRemoval.request.modelIds);
      } else if (e.state !== 'pending') {
        pendingBulkRemovalIds.delete(e.nonce);
      }
      const pendingHeaderRemovalIds = new Map(s.pendingHeaderRemovalIds);
      if (e.state === 'pending' && headerPending && headerTree.request?.state === 'pending') {
        pendingHeaderRemovalIds.set(e.nonce, headerTree.request.modelIds);
      } else if (e.state !== 'pending') pendingHeaderRemovalIds.delete(e.nonce);
      const headerExpected = new Set(headerOutstanding?.nonce === e.nonce
        ? headerOutstanding.modelIds : s.pendingHeaderRemovalIds.get(e.nonce) ?? []);
      const everyExpected = new Set([...expected, ...headerExpected]);
      const seen = new Set<string>();
      const effects: Effect[] = [];
      if ((correlated || headerExpected.size > 0) && e.state === 'acknowledged') {
        for (const result of e.results ?? []) {
          if (!everyExpected.has(result.model_id) || seen.has(result.model_id)) continue;
          seen.add(result.model_id);
          if (result.result === 'forgotten') {
            effects.push({ kind: 'forget-explorer-location', modelId: result.model_id });
          }
        }
      }
      const forgotten = e.state === 'acknowledged'
        ? (e.results ?? []).filter((result) => everyExpected.has(result.model_id)
          && result.result === 'forgotten').map((result) => result.model_id)
        : [];
      const leaving = forgotten.some(id => s.navigation.openModel === id
        || s.navigation.spawnedStack.includes(id));
      const closed = leaving ? closeRemovedConversation(s.navigation, removedEditor)
        : { state: s.navigation, effects: [] };
      const settledRemoval = leaving && removal.forget !== undefined
        && forgotten.includes(removal.forget.modelId) ? retireFeedback(removal) : removal;
      return { state: { ...s, removal: settledRemoval, bulkRemoval, pendingBulkRemovalIds, pendingHeaderRemovalIds,
        navigation: closed.state,
        chat: chatForgotten(s.chat, forgotten),
        finished: forgotten.length === 0 ? s.finished
          : finishedRemoved(s.finished, forgotten, knownRemovalTops(s, forgotten)) }, effects: [...closed.effects, ...effects] };
    }
    case 'file-listing': {
      // Ignore late file listings after closing the explorer or changing
      // resident. Preserve the whole state by reference, as navigation does,
      // so the shell detects no change without deep comparison.
      const t = previewOwnsRead(s.navigation, e.modelId, e.path) ? previewRead(s.navigation, e)
        : editorOwnsRead(s.navigation, e.modelId, e.path)
        ? editorListing(s.navigation, e) : fileListing(s.navigation, e);
      if (t.state === s.navigation) return { state: s, effects: t.effects };
      return { state: { ...s, navigation: t.state }, effects: t.effects };
    }
    case 'file-window': {
      const t = previewOwnsRead(s.navigation, e.modelId, askedPath(e)) ? previewRead(s.navigation, e)
        : editorOwnsRead(s.navigation, e.modelId, askedPath(e))
        ? editorWindow(s.navigation, e) : fileWindow(s.navigation, e);
      if (t.state === s.navigation) return { state: s, effects: t.effects };
      return { state: { ...s, navigation: t.state }, effects: t.effects };
    }
    case 'read-unanswered': {
      const t = previewOwnsRead(s.navigation, e.modelId, e.path) ? previewRead(s.navigation, e)
        : editorOwnsRead(s.navigation, e.modelId, e.path)
        ? editorReadUnanswered(s.navigation, e.modelId, e.path) : readUnanswered(s.navigation, e);
      if (t.state === s.navigation) return { state: s, effects: t.effects };
      return { state: { ...s, navigation: t.state }, effects: t.effects };
    }
    case 'read-window': {
      const t = readWindow(s.navigation, e);
      if (t.state === s.navigation) return { state: s, effects: t.effects };
      return { state: { ...s, navigation: t.state }, effects: t.effects };
    }
    case 'read-jump': {
      const t = readJump(s.navigation, e);
      if (t.state === s.navigation) return { state: s, effects: t.effects };
      return { state: { ...s, navigation: t.state }, effects: t.effects };
    }
    // A queued read is sent without a separate effect after the preceding
    // answer clears `loading`. Re-arm it here so extending the span still
    // shows a pending read.
    case 'read-queue-released': {
      // The editor reads one window at a time and shows no spinner per window.
      if (editorOwnsRead(s.navigation, e.modelId, e.path)) return { state: s, effects: [] };
      const t = readReleased(s.navigation, e);
      if (t.state === s.navigation) return { state: s, effects: t.effects };
      return { state: { ...s, navigation: t.state }, effects: t.effects };
    }
    // Preserve whole-state identity when navigation rejects a late preview
    // answer so the shell detects no change without deep comparison.
    case 'preview-ready': {
      const t = previewReady(s.navigation, e);
      if (t.state === s.navigation) return { state: s, effects: t.effects };
      return { state: { ...s, navigation: t.state }, effects: t.effects };
    }
    case 'preview-refused': {
      const t = previewRefused(s.navigation, e);
      if (t.state === s.navigation) return {state: s, effects: t.effects};
      return {state: {...s, navigation: t.state}, effects: t.effects};
    }
    case 'preview-unanswered': {
      const t = previewUnanswered(s.navigation, e);
      if (t.state === s.navigation) return { state: s, effects: t.effects };
      return { state: { ...s, navigation: t.state }, effects: t.effects };
    }
    // Match app-open outcomes against the screen’s newest send. Preserve
    // state identity for answers to superseded opens.
    case 'app-ready':
    case 'app-refused':
    case 'app-refused-boundary':
    case 'app-unanswered': {
      const t = e.kind === 'app-ready' ? appReady(s.navigation, e)
        : e.kind === 'app-refused' ? appRefused(s.navigation, e)
          : e.kind === 'app-refused-boundary' ? appBoundaryRefused(s.navigation, e)
            : appUnanswered(s.navigation, e);
      if (t.state === s.navigation) return { state: s, effects: t.effects };
      return { state: { ...s, navigation: t.state }, effects: t.effects };
    }
    case 'listing': {
      // A late listing must not reopen a closed browser. Preserve whole-state
      // identity when navigation rejects it so the shell detects no change.
      const t = listing(s.navigation, e);
      if (t.state === s.navigation) return { state: s, effects: t.effects };
      return { state: { ...s, navigation: t.state }, effects: t.effects };
    }
    case 'error': {
      // Share the visible frame-error flag for connection errors. Annotate
      // listing and file errors on their open screens. Keep other errors on the
      // landing so they are not misattributed to a directory.
      const t = raiseError(s.errors, e.message);
      const ed = s.navigation.editor;
      const nav = e.about === 'listing' ? browseError(s.navigation)
        : e.about === 'files' && ed && editorLoading(s.navigation)
          ? editorReadUnanswered(s.navigation, ed.modelId, ed.path)
          : e.about === 'files' ? filesError(s.navigation)
            : null;
      return {
        state: { ...s, errors: t.state, navigation: nav ? nav.state : s.navigation },
        effects: [...t.effects, ...(nav?.effects ?? [])],
      };
    }
    case 'launch':
      return applyLaunch(s, e);
    case 'ui-launch':
      // Record the nonce before applying the synchronous pending launch
      // event so it matches the current request.
      return applyLaunch({ ...s, lifecycle: launchRequested(s.lifecycle, e.nonce, e.name) },
        { kind: 'launch', nonce: e.nonce, state: 'pending' });
    case 'ui-open-session': {
      const t = openSession(s.navigation, e.modelId);
      return {
        // Clear feedback tied to the previous trace route and list visit.
        state: { ...s, navigation: t.state, removal: retireFeedback(s.removal),
          bulkRemoval: leaveBulkSelection(s.bulkRemoval) },
        effects: t.effects,
      };
    }
    case 'ui-open-spawned-pane': {
      if (s.navigation.openModel !== e.ownerId) return { state: s, effects: [] };
      const rows = allRows(s);
      const owner = rows.find((row) => row.id === e.ownerId);
      const corroboratedIndependent = owner?.execution_kind === 'independent'
        && owner.execution_owner_id === e.ownerId && owner.authority_owner_id === e.ownerId;
      if (!owner || (directChildren(rows, e.ownerId).length === 0
        && (owner.finished_children ?? 0) === 0
        && !projectionOwnerIds(s.trace).has(e.ownerId) && !corroboratedIndependent)) {
        return { state: s, effects: [] };
      }
      const t = openSpawnedPane(s.navigation, e.ownerId);
      return { state: { ...s, navigation: t.state,
        bulkRemoval: leaveBulkSelection(s.bulkRemoval) }, effects: t.effects };
    }
    case 'ui-open-spawned-child': {
      const unidentified = unidentifiedOwnerOf(e.childId) === e.parentId
        && s.trace.unidentifiedOwners.has(e.parentId);
      const rows = allRows(s);
      // Open found rows through `ui-open-found` on their own read-only screen.
      if (!unidentified && !directChildren(rows, e.parentId)
        .some((row) => row.id === e.childId && row.origin !== 'found')) {
        return { state: s, effects: [] };
      }
      const t = openSpawnedChild(s.navigation, e.parentId, e.childId);
      if (t.state === s.navigation) return { state: s, effects: [] };
      return {
        state: { ...s, navigation: t.state, removal: retireFeedback(s.removal),
          bulkRemoval: leaveBulkSelection(s.bulkRemoval) },
        effects: t.effects,
      };
    }
    case 'ui-list-finished-children': {
      if (s.navigation.openModel !== e.parentId || s.navigation.conversationPane !== 'spawned') {
        return { state: s, effects: [] };
      }
      const rows = allRows(s);
      const parent = rows.find((row) => row.id === e.parentId);
      const actualTop = topLevelId(rows, e.parentId) ?? s.finished.topById.get(e.parentId);
      const walk = s.finished.walks.get(e.parentId);
      const alreadyPending = [...s.finished.requests.values()].some((request) =>
        request.kind === 'list' && request.parentId === e.parentId);
      const validCursor = e.after === undefined || walk?.next === e.after;
      if (!parent || (parent.finished_children ?? 0) === 0 || actualTop !== e.topId
        || alreadyPending || !validCursor) return { state: s, effects: [] };
      return { state: s, effects: [{ kind: 'send-finished-list', parentId: e.parentId,
        topId: e.topId, ...(e.after !== undefined ? { after: e.after } : {}) }] };
    }
    case 'ui-open-found': {

      const listed = directChildren(allRows(s), e.ownerId)
        .some((row) => row.id === e.foundId && row.origin === 'found');
      if (!listed) return { state: s, effects: [] };
      const t = openFound(s.navigation, e.ownerId, e.foundId);
      if (t.state === s.navigation) return { state: s, effects: [] };
      return { state: { ...s, navigation: t.state, bulkRemoval: leaveBulkSelection(s.bulkRemoval) },
        effects: t.effects };
    }
    // Keep request correlation in the model and pages in the shell’s
    // found screen. Deliver accepted answers as effects and ignore other answers.
    case 'found-opened':
      return { state: { ...s, foundAsk: foundAskOpened(e.foundId) }, effects: [] };
    case 'found-closed':
      return s.foundAsk === null ? { state: s, effects: [] } : { state: { ...s, foundAsk: null }, effects: [] };
    case 'found-asked': {
      if (s.foundAsk === null || s.foundAsk.foundId !== e.foundId) return { state: s, effects: [] };
      const foundAsk = foundAsked(s.foundAsk, e.cursorKind, e.nonce);
      return { state: foundAsk === s.foundAsk ? s : { ...s, foundAsk }, effects: [] };
    }
    case 'found-transcript':
    case 'found-transcript-unanswered': {
      const settled = e.kind === 'found-transcript'
        ? foundAnswered(s.foundAsk, e.foundId, e.nonce, e.cursor, e.page.refused !== undefined)
        : foundUnanswered(s.foundAsk, e.foundId, e.nonce);
      if (settled === null) return { state: s, effects: [] };
      const effects: Effect[] = [e.kind === 'found-transcript'
        ? { kind: 'found-page', answer: { foundId: e.foundId, nonce: e.nonce, cursor: e.cursor, page: e.page } }
        : { kind: 'found-silence', foundId: e.foundId }];
      return { state: { ...s, foundAsk: settled.state }, effects };
    }

    case 'launch-models-asked':
      return { state: { ...s, launchModels: launchModelsAsked(e.row, e.nonce) }, effects: [] };
    // Only the newest launch-model request may update the list. Its
    // refusal’s landing message comes from the `refused` frame.
    case 'launch-models':
    case 'launch-models-unanswered':
    case 'launch-models-refused': {
      const launchModels = launchModelsSettled(s.launchModels, e);
      return { state: launchModels === s.launchModels ? s : { ...s, launchModels }, effects: [] };
    }
    // Keep path request state here. Effects update the shell’s drawn-message
    // cache with resolved paths.
    case 'path-request': {
      const pathLinks = pathRequested(s.pathLinks, e.modelId, e.nonce, e.candidates, e.messages);
      return { state: pathLinks === s.pathLinks ? s : { ...s, pathLinks }, effects: [] };
    }
    case 'file-path-request': {
      const pathLinks = fileResolveAsked(s.pathLinks, e.modelId, e.nonce);
      return { state: pathLinks === s.pathLinks ? s : { ...s, pathLinks }, effects: [] };
    }
    case 'ui-file-resolve-wanted': {
      const ed = s.navigation.editor;
      if (!ed || ed.modelId !== e.modelId || ed.path !== e.path) return { state: s, effects: [] };
      const pathLinks = fileResolveWanted(s.pathLinks, e.modelId, e.path, e.candidates);
      return { state: pathLinks === s.pathLinks ? s : { ...s, pathLinks }, effects: [] };
    }
    // An answer to a file batch goes to the open file, never to the chat.
    case 'resolve-paths':
    case 'resolve-paths-unanswered':
    case 'path-request-unsent': {
      if (isFileRequest(s.pathLinks, e.nonce)) {
        // A file request is pending under this nonce, so it has a path.
        const asked = s.pathLinks.pending.get(e.nonce) as FilePathRequest;
        if (e.kind !== 'resolve-paths') {
          const failed = editorResolveFailed(s.navigation, asked.modelId, asked.path);
          return {
            state: { ...s, pathLinks: fileUnsent(s.pathLinks, e.nonce), navigation: failed.state },
            effects: failed.effects,
          };
        }
        const r = fileResolved(s.pathLinks, e.nonce, e.answer);
        const t = r.answered
          ? editorResolved(s.navigation, r.answered.modelId, r.answered.path, r.answered.results)
          : r.state !== s.pathLinks ? editorResolveFailed(s.navigation, asked.modelId, asked.path)
            : { state: s.navigation, effects: [] };
        return { state: { ...s, pathLinks: r.state, navigation: t.state }, effects: t.effects };
      }
      const t = e.kind === 'resolve-paths' ? pathAnswered(s.pathLinks, e.nonce, e.answer)
        : pathUnsent(s.pathLinks, e.nonce);
      return { state: t.state === s.pathLinks ? s : { ...s, pathLinks: t.state }, effects: t.effects };
    }
    case 'finished-children-started': {
      const request = e.request;
      const finished = request.kind === 'list'
        ? startWalk(s.finished, request.parentId, e.nonce, request.after, request.topId)
        : startIds(s.finished, request.topId, request.ids, e.nonce);
      return { state: finished === s.finished ? s : { ...s, finished }, effects: [] };
    }
    case 'finished-children': {
      const request = s.finished.requests.get(e.answer.nonce);
      const answerGeneration = 'rows' in e.answer ? e.answer.finished_generation : undefined;
      const headerGeneration = request?.kind === 'list'
        ? s.removal.tree.tree?.generations.get(request.topId) : undefined;
      const landingGeneration = request?.kind === 'list'
        ? s.bulkRemoval.tree?.generations.get(request.topId) : undefined;
      const headerChanged = answerGeneration !== undefined && headerGeneration !== undefined
        && headerGeneration !== answerGeneration;
      const landingChanged = answerGeneration !== undefined && landingGeneration !== undefined
        && landingGeneration !== answerGeneration;
      const changed = 'rows' in e.answer
        ? pageArrived(s.finished, e.answer.nonce, e.answer)
        : rowsById(s.finished, e.answer.nonce, e.answer);
      if (changed.state === s.finished) return { state: s, effects: askEffects(changed.asks) };
      let withFinished = { ...s, finished: changed.state };
      const refresh: Effect[] = [];
      if (request?.kind === 'ids') {
        const previous = s.finished.generations.get(request.topId);
        if (previous !== undefined && previous !== changed.state.generations.get(request.topId)) {
          withFinished = onFinishedGeneration(withFinished, request.topId, allRows(s), refresh);
        }
      }
      const { removal, bulkRemoval } = withFinished;
      const rows = allRows(withFinished);
      // A map can retain the old count until this lookup returns. Reconcile
      // the pane only, since other ancestors may still be awaiting lookup.
      if (s.navigation.conversationPane === 'spawned' && 'entries' in e.answer
        && e.answer.entries.some((entry) => entry.id === s.navigation.openModel && 'row' in entry)) {
        const { conversationPane } = reconcileSpawnedNavigation(
          s.navigation, rows, projectionOwnerIds(s.trace),
        );
        withFinished = { ...withFinished, navigation: { ...s.navigation, conversationPane } };
      }
      const headerRootsValid = treeRemovalRootsStillEligible(
        removal.tree, rows, (root, all) => canRemoveConversation(root, all),
      );
      const landingRootsValid = treeRemovalRootsStillEligible(
        bulkRemoval, rows, (root, all) => bulkRemoval.scope !== undefined
          && isBulkRemovalEligible(root, bulkRemoval.scope, all),
      );
      const headerAdvanced = removal.tree.request?.state === 'pending'
        ? { state: removal.tree, effects: [] }
        : headerChanged || !headerRootsValid ? cancelTreeRemoval(removal.tree)
        : advanceTreeRemoval(removal.tree, changed.state, rows);
      const landingAdvanced = bulkRemoval.request?.state === 'pending'
        ? { state: bulkRemoval, effects: [] }
        : landingChanged || !landingRootsValid ? cancelTreeRemoval(bulkRemoval)
        : advanceTreeRemoval(bulkRemoval, changed.state, rows);
      const header = revalidateTreeRemoval(
        headerAdvanced.state, rows, (root, all) => canRemoveConversation(root, all),
      );
      const landing = revalidateTreeRemoval(
        landingAdvanced.state, rows,
        (root, all) => bulkRemoval.scope !== undefined
          && isBulkRemovalEligible(root, bulkRemoval.scope, all),
      );
      const root = header.state.tree?.roots[0];
      return { state: { ...withFinished,
          removal: { ...removal, tree: header.state,
            confirming: header.state.tree === undefined
              ? sheetAfterTree(removal.tree, header.state, removal.confirming)
              : header.state.confirming && root !== undefined
                && (removal.confirming === null || removal.confirming === root)
                ? root : removal.confirming },
          bulkRemoval: landing.state,
        }, effects: [...refresh, ...(headerChanged || landingChanged ? [] : askEffects(changed.asks)),
          ...(header.state.tree ? headerAdvanced.effects : []),
          ...(landing.state.tree ? landingAdvanced.effects : [])] };
    }
    case 'finished-children-unanswered': {
      const request = s.finished.requests.get(e.nonce);
      const finished = finishedTimedOut(s.finished, e.nonce);
      const headerInterrupted = request?.kind === 'list'
        && s.removal.tree.tree?.pending[0]?.parentId === request.parentId;
      const landingInterrupted = request?.kind === 'list'
        && s.bulkRemoval.tree?.pending[0]?.parentId === request.parentId;
      return { state: finished === s.finished && !headerInterrupted && !landingInterrupted ? s : {
        ...s, finished,
        removal: headerInterrupted ? { ...s.removal,
          tree: cancelTreeRemoval(s.removal.tree).state,
          confirming: sheetAfterTree(s.removal.tree, cancelTreeRemoval(s.removal.tree).state,
            s.removal.confirming) } : s.removal,
        bulkRemoval: landingInterrupted ? cancelTreeRemoval(s.bulkRemoval).state : s.bulkRemoval,
      }, effects: [] };
    }
    case 'ui-show-conversation-pane': {
      const t = showConversationPane(s.navigation, e.ownerId);
      return { state: { ...s, navigation: t.state,
        bulkRemoval: leaveBulkSelection(s.bulkRemoval) }, effects: t.effects };
    }
    case 'ui-back': {
      const t = navBack(s.navigation);
      return { state: { ...s, navigation: t.state,
        bulkRemoval: leaveBulkSelection(s.bulkRemoval) }, effects: t.effects };
    }
    case 'ui-confirm-forget': {
      const modelId = e.modelId;
      if (modelId === null) {
        return { state: { ...s, removal: confirmForget(s.removal, null).state }, effects: [] };
      }
      const rows = allRows(s);
      if (!rows.some((row) => row.id === modelId) || !needsTreeRemoval(rows, modelId)) {
        return { state: { ...s, removal: confirmForget(s.removal, modelId).state }, effects: [] };
      }
      // Keep the existing pending request when reopening its sheet.
      // Starting a new walk would replace that request.
      if (removalPending(s, modelId)) {
        return { state: { ...s, removal: { ...confirmForget(s.removal, modelId).state,
          forget: { modelId, state: 'pending' } } }, effects: [] };
      }
      const prepared = { ...initialBulkRemoval, active: true, scope: { kind: 'all' as const },
        selected: new Set(removalClosure(rows, modelId).map((row) => row.id)) };
      const walked = beginTreeRemoval(prepared, [modelId], rows);
      return { state: { ...s, removal: { ...s.removal, forget: undefined, tree: walked.state,
        confirming: walked.state.confirming ? modelId : null } }, effects: [...walked.effects] };
    }
    case 'ui-forget': {
      const tree = s.removal.tree;
      if (tree.tree?.roots.includes(e.modelId)) {
        if (tree.request?.state === 'pending' || !tree.confirming) return { state: s, effects: [] };
        const prepared = prepareTreeRemovalSend(
          tree, allRows(s), (root, all) => canRemoveConversation(root, all),
        );
        const state = prepared.state === tree ? s
          : { ...s, removal: { ...s.removal, tree: prepared.state, confirming: null } };
        return { state, effects: prepared.modelIds.length > 0
          ? [{ kind: 'send-forget-many', modelIds: prepared.modelIds }] : [] };
      }
      // Reopened sheets must retain pending requests to avoid duplicates.
      // The daemon could answer a duplicate `not-found` while removal is running.
      const alreadyPending = e.forgetPending || removalPending(s, e.modelId);
      const t = requestForget(s.removal, e.modelId, { alreadyPending });
      return { state: { ...s, removal: t.state }, effects: t.effects };
    }
    case 'ui-open-browser': {
      const t = openBrowser(s.navigation);
      return {
        state: {
          ...s, navigation: t.state, activity: clearNotice(s.activity).state, removal: retireFeedback(s.removal),
          bulkRemoval: leaveBulkSelection(s.bulkRemoval),
        },
        effects: t.effects,
      };
    }
    case 'ui-open-settings':
      return {
        state: { ...s, navigation: openSettings(s.navigation).state },
        effects: [{ kind: 'send-list-devices' }, { kind: 'send-usage-limits' }],
      };
    case 'ui-close-settings':
      return {
        state: {
          ...s, navigation: closeSettings(s.navigation).state,
          devices: s.devices.owed ? { ...s.devices, owed: false } : s.devices,
          limits: s.limits.owed ? { ...s.limits, owed: false } : s.limits,
        },
        effects: [],
      };
    case 'ui-check-limits':
      return { state: s, effects: [{ kind: 'send-usage-limits' }] };
    case 'devices-ask-sent': {
      const devices = devicesAskSent(s.devices, e.sent);
      return { state: devices === s.devices ? s : { ...s, devices }, effects: [] };
    }
    case 'limits-ask-sent': {
      const t = limitsAskSent(s.limits, e.sent);
      return { state: { ...s, limits: t.state }, effects: t.effects };
    }
    case 'revoke-sent': {
      const t = revokeAsked(s.devices, e.deviceId, e.nonce);
      return { state: { ...s, devices: t.state }, effects: t.effects };
    }
    case 'app-open-sent':
      return { state: { ...s, navigation: appOpenSent(s.navigation, e.screen, e.nonce) }, effects: [] };

    case 'devices-listed': {
      const t = devicesListed(s.devices, e.devices);
      return { state: { ...s, devices: t.state }, effects: t.effects };
    }
    case 'rename-refused': {
      const t = renameRefused(s.devices, e.reason);
      return { state: { ...s, devices: t.state }, effects: t.effects };
    }
    // Request a fresh listing after a successful revoke because listings
    // are direct, unstored answers. Retire the pending revoke before requesting
    // the listing so it cannot be mistaken for the revoke outcome.
    case 'revoke-acked': {
      const t = revokeAcked(s.devices, e);
      return {
        state: { ...s, devices: t.state },
        effects: [...t.effects, ...(e.ok ? [{ kind: 'send-list-devices' } as const] : [])],
      };
    }
    case 'revoke-unanswered': {
      const t = revokeUnanswered(s.devices, e.nonce);
      return { state: { ...s, devices: t.state }, effects: t.effects };
    }

    case 'usage-limits': {
      const t = limitsAnswered(s.limits, e.limits);
      return { state: { ...s, limits: t.state }, effects: t.effects };
    }
    case 'usage-limits-unanswered': {
      const t = limitsUnanswered(s.limits);
      return { state: { ...s, limits: t.state }, effects: t.effects };
    }
    // The shell’s `DictationController` consumes these correlated events.
    case 'dictation-ready':
    case 'dictation-partial':
    case 'dictation-final':
    case 'dictation-failed':
      return { state: s, effects: [] };
    case 'file-write':
    case 'write-unanswered':
      return editorStep(s, fileWrite(s.navigation, e));
    case 'editor-hashed':
      return editorStep(s, editorHashed(s.navigation, e.modelId, e.path, e.sha256));
    case 'diagnostics-refused':
      return { state: s, effects: [] };
    case 'ui-open-file':
      return editorStep(s, openFile(s.navigation, e.modelId, e.path, e.from,
        { screen: e.screen, ...(e.size !== undefined ? { size: e.size } : {}) }, e.edited));
    case 'ui-file-back':
      return editorStep(s, fileBack(s.navigation, e.edited));
    case 'ui-editor-dirty':
      return editorStep(s, editorDirty(s.navigation, e.dirty));
    case 'ui-leave-editor':
      return editorStep(s, leaveEditor(s.navigation, e.to, e.edited));
    case 'ui-resolve-conflict':
      return editorStep(s, resolveConflict(s.navigation, e.choice, e.resend));
    case 'ui-show-rendered':
      return editorStep(s, showRendered(s.navigation, e.on, e.edited));
    case 'ui-editor-retry':
      return editorStep(s, editorRetry(s.navigation));
    case 'ui-pdf-failed': {
      const t = pdfFailed(s.navigation, e.token);
      return { state: t.state === s.navigation ? s : { ...s, navigation: t.state }, effects: t.effects };
    }
    default: {
      // The `never` binding makes missing event cases a compile error.
      const _exhaustive: never = e;
      return { state: s, effects: [] };
    }
  }
}

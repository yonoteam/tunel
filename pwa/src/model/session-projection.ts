import type { SessionState } from '../views/types.js';
import type { AppState } from './types.js';
import { isLive } from '../state.js';
import { conversationChannel, directChildren, descendants, nativeControls, unidentifiedOwnerOf } from './workspaces.js';
import { canRemoveConversation } from './removal.js';
import { gapFor } from './trace.js';
import { pendingHarnessModel, reportedHarnessModel } from './harness-model.js';
import { rowsUnion, topLevelId } from './finished.js';

export interface SessionProjectionInput {
  readonly state: AppState;
  readonly modelId: string;
  readonly display: SessionState['display'];
  readonly frames: SessionState['frames'];
  readonly removal: SessionState['removal'];
}

export function projectSession(input: SessionProjectionInput): SessionState {
  const { state, modelId, display, removal } = input;
  const { activity, link, navigation, trace, chat, lifecycle, approvals, bulkRemoval } = state;
  const rows = rowsUnion(activity.models, state.finished);
  const unidentifiedOf = unidentifiedOwnerOf(modelId);
  const unidentifiedOwner = unidentifiedOf === undefined ? undefined : rows.find((m) => m.id === unidentifiedOf);
  const row = unidentifiedOf === undefined
    ? rows.find((m) => m.id === modelId) ?? state.finished.gone.get(modelId) : undefined;
  const isNative = row?.execution_kind === 'native';
  const nativePolicy = isNative && row ? nativeControls(row, descendants(rows, modelId).length > 0) : undefined;
  // A displayed native owner must independently corroborate both owner ids;
  // ancestry alone is not authority.
  const ownerId = isNative ? row.execution_owner_id : undefined;
  const ownerRow = ownerId === undefined ? undefined : rows.find((candidate) => candidate.id === ownerId);
  const trustedOwner = ownerId !== undefined && row?.authority_owner_id === ownerId
    && ownerRow?.execution_kind === 'independent'
    && ownerRow.execution_owner_id === ownerId && ownerRow.authority_owner_id === ownerId ? ownerRow : undefined;
  const hasUnidentified = trace.unidentifiedOwners.has(modelId);
  const immediateChildren = directChildren(activity.models, modelId);
  const finishedWalk = state.finished.walks.get(modelId);
  const mapIds = new Set(activity.models.map((candidate) => candidate.id));
  const finishedRows = (finishedWalk?.rows ?? [])
    .map((candidate) => rows.find((row) => row.id === candidate.id) ?? candidate)
    .filter((candidate) => candidate.parent_id === modelId && !mapIds.has(candidate.id));
  const finishedTotal = row?.finished_children ?? 0;
  const finishedTop = topLevelId(rows, modelId) ?? state.finished.topById.get(modelId) ?? modelId;
  const corroboratedIndependent = row?.execution_kind === 'independent'
    && row.execution_owner_id === modelId && row.authority_owner_id === modelId;
  const nativeGeneration = isNative ? row.native_generation : undefined;
  const nativeCancellation = lifecycle.nativeCancellations.get(modelId);
  const nativeSession: SessionState['native'] = unidentifiedOf !== undefined ? {
    nativeState: 'unknown', nativeGeneration: undefined, executionScope: 'unknown', cooperativeCancelMeasured: false,
    controls: { directInput: false, cancellation: 'disabled', retire: false, contextUsage: false, modelSelection: false, compaction: false, fileRoot: false },
    owner: unidentifiedOwner ? { id: unidentifiedOwner.id, name: unidentifiedOwner.name, scope: 'unknown' } : null,
  } : isNative && row && nativePolicy ? {
    nativeState: row.native_state, nativeGeneration, executionScope: row.execution_scope,
    cooperativeCancelMeasured: row.native_capabilities.cooperative_cancel === true && nativeGeneration !== undefined,
    controls: nativePolicy,
    ...(nativeCancellation !== undefined ? { cancellation: nativeCancellation } : {}),
    owner: trustedOwner ? { id: trustedOwner.id, name: trustedOwner.name, scope: row.execution_scope } : null,
  } : undefined;
  const openGap = gapFor(trace, conversationChannel(modelId));
  const nativeGap = gapFor(trace, `native-unattributed/${modelId}`);
  // Use the same reported value for the title and pending-switch decision.
  const reported = reportedHarnessModel(row, trace.harnessModels, modelId);
  const switchingTo = pendingHarnessModel(lifecycle.harnessModelSwitches.get(modelId), reported);
  return {
    // A newly launched session may emit trace before its activity row arrives.
    mode: row && !isLive(row.state) ? 'stopped' : row?.state === 'unreachable' ? 'unreachable' : 'running',
    backTarget: navigation.conversationPane === 'spawned' ? 'conversation' : navigation.spawnedStack.length > 0 ? 'spawned' : 'workspaces',
    stateWord: unidentifiedOf !== undefined ? 'unknown' : isNative ? row.native_state ?? row.state : row?.state ?? 'running',
    ...(unidentifiedOf !== undefined ? { title: 'Unidentified sub-agent' } : isNative ? { title: row.native_task_label ?? row.name } : {}),
    canRemove: row !== undefined && link.connState === 'live' && canRemoveConversation(row, rows),
    removal, bulkRemoval, allModels: rows, bulkConnected: link.connState === 'live',
    stopping: row?.stopping === true, display, frames: input.frames, coordinatorMessages: trace.coordinatorMessages,
    gap: openGap ? { count: openGap.count } : null,
    stop: lifecycle.stops.get(unidentifiedOf ?? trustedOwner?.id ?? modelId) ?? null,
    resume: isNative ? null : lifecycle.resumes.get(modelId) ?? null,
    chat: chat.chats.get(modelId) ?? null,
    // The view takes a mutable map, so never expose the model's readonly map.
    approvals: new Map(approvals.byModel.get(modelId) ?? []),
    draft: chat.drafts.get(modelId), stoppedAt: row?.last_activity, dir: row?.dir,
    harness: row?.harness ?? unidentifiedOwner?.harness, harnessModel: reported,
    ...(row?.provider !== undefined ? { provider: row.provider } : {}),
    ...(switchingTo !== null ? { switchingTo } : {}),
    modelPickerOpen: navigation.modelPickerFor === modelId,
    ...(lifecycle.harnessModelSwitches.get(modelId) !== undefined ? { harnessModelSwitch: lifecycle.harnessModelSwitches.get(modelId)! } : {}),
    ...(row !== undefined ? { row } : {}), ...(nativeSession !== undefined ? { native: nativeSession } : {}),
    pane: navigation.conversationPane,
    spawnedPaneAvailable: corroboratedIndependent || immediateChildren.length > 0
      || finishedTotal > 0 || hasUnidentified,
    spawnedPane: { children: immediateChildren, unidentified: hasUnidentified,
      gap: nativeGap ? { count: nativeGap.count } : null,
      finished: { total: finishedTotal, failed: row?.failed_children ?? 0, topId: finishedTop,
        phase: finishedWalk?.phase ?? 'idle', rows: finishedRows,
        ...(finishedWalk?.next !== undefined ? { next: finishedWalk.next } : {}) } },
    compactOpen: navigation.compactFor === modelId,
    ...(lifecycle.compacts.get(modelId) !== undefined ? { compact: lifecycle.compacts.get(modelId)! } : {}),
  };
}

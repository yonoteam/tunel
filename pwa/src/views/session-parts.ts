import type { ConversationLink } from './link-indicator.js';
import type { CompactStatus, HarnessModelSwitch } from '../model/types.js';
import type { BulkRemovalState } from '../model/bulk-removal.js';
import { el, clockTime, pathIcon, recordBubble, unfold } from './parts.js';
import { approvalRow, approvalResolvedRow } from './approval.js';
import type {
  Handlers, Harness, StopStatus, ResumeStatus, ChatStatus, ApprovalStatus, ListView, ModelRow, Provider,} from './types.js';
import type { Frame } from '../wire.js';
import type {
  ActivityRow, CoordinatorProjection, NativeCancellationStatus, NativeControls,
} from '../model/types.js';
import { failureLead, type ApprovalOutcome, type TraceItem } from '../model/trace-rows.js';
import type { DisplayPrefs } from '../store.js';
import { pathCandidates, renderMarkdown, upgradeMarkdownPaths, type MarkdownOptions } from './markdown.js';
import { noteMessage, resolvedFor, type PathMessageCache } from '../model/path-links.js';
import { undeliveredLine } from '../model/server-words.js';
import {
  EXPLAIN_LEAD, GRANT_OUTCOME_PREVIEW, GRANT_PHASE_PREVIEW, GRANT_REASON_SENTENCE, IMPORTED_SUFFIX,
  NOTE_TITLE, RECORD_TITLE, RESULT_TITLE, SPAWN_OUTCOME_PREVIEW, STARTED_TITLE, SUB_AGENT_TITLE, UNKNOWN_RECORD_LABEL,
  WRITE_ACCESS_TITLE, recordPreview, COMPACTED_TITLE, NOT_COMPACTED_TITLE, COMPACTION_FACT, compactedPreview,
  tokenCount, tookSeconds, USAGE_LIMIT_TITLE, usageLimitPreview, MESSAGE_TITLE, UNJOINED_PREVIEW, WITHHELD_WORDS,
} from '../model/trace-words.js';

const messageBubbles = new WeakMap<Element, { seq: number; onPath: (path: string) => void; resolved: string }>();

export function notePathMessages(items: readonly TraceItem[], seq: number, modelId: string, state: PathMessageCache): void {
  const candidates: string[] = [];
  let hasMessage = false;
  const pending = [...items];
  for (let item = pending.shift(); item; item = pending.shift()) {
    if (item.kind === 'text' && item.role !== 'user') {
      hasMessage = true;
      candidates.push(...pathCandidates(item.text).map((p) => p.candidate));
    }
    if (item.kind === 'nativePeerTurn' || item.kind === 'nativeClaudeHistory') pending.push(...item.items);
    if (item.kind === 'imported') pending.push(item.item);
  }
  if (hasMessage) noteMessage(state, modelId, seq, candidates);
}

/** Upgrade changed path maps without replacing unrelated Markdown nodes,
 *  preserving scrollers and already-resolved buttons. */
export function refreshPathBubbles(tail: HTMLElement, modelId: string, state: PathMessageCache): void {
  for (const bubble of tail.querySelectorAll<HTMLElement>('.tbubble.is-md')) {
    const message = messageBubbles.get(bubble);
    if (!message) continue;
    const resolved = resolvedFor(state, modelId, message.seq);
    const key = JSON.stringify([...resolved]);
    if (key === message.resolved) continue;
    upgradeMarkdownPaths(bubble, resolved, message.onPath);
    message.resolved = key;
  }
}

export { pathIcon };
// Point right for sending. A left-pointing apex was read as Reply at thumb size.
export const sendIcon = () => pathIcon(['M19 12l-14-7 5 7-5 7z'], 'i');
// Share the halt icon with stop and resume banners in `session-status.ts`.
export const crossIcon = () => pathIcon(['M6 6l12 12M18 6L6 18']);

/** The composer row limit preserves space for the conversation. */
export const COMPOSER_MAX_ROWS = 4;

/** The stage labels share delivery wording between initial rows and in-place stage updates. */
const COORDINATOR_STAGE_LABEL: Record<string, string> = {
  pending: 'Waiting to send',
  'transport-accepted': 'Sent',
  'harness-accepted': 'Received',
  delivered: 'Delivered',
  refused: 'Refused',
  unknown: 'Delivery unknown',
};

export function coordinatorStageLabel(stage: string): string {
  return COORDINATOR_STAGE_LABEL[stage] ?? `Delivery status: ${stage}`;
}

export function restageCoordinatorRow(row: Element, stage: string): void {
  row.setAttribute('data-coordinator-stage', stage);
  const line = row.querySelector(':scope > .coordinator-delivery');
  if (line) line.textContent = coordinatorStageLabel(stage);
}

/** Tool disclosures retain `open` on their DOM nodes during tail appends.
 *  A replacement row can restore the disclosure by its history key.
 *  This function renders one item and cannot reconstruct neighboring state.
 *
 *  Every kind carries `data-line` so callers can enumerate rows uniformly.
 *  Context supplies approval state, native-child navigation and message display
 *  and path-resolution dependencies. */
export function traceRow(item: TraceItem, ts: number, ctx: TraceContext): HTMLElement {
  switch (item.kind) {
    case 'nativePeerTurn': {
      // Quote the child's message to explain the parent's reply. Keep raw source
      // behind a disclosure so provenance remains inspectable without obscuring it.
      const row = el('div', { className: 'native-peer-turn' });
      row.setAttribute('data-line', '');
      row.setAttribute('data-native-peer-turn', item.itemUuid);
      row.appendChild(el('div', { className: 'eyebrow' }, 'Parent · in reply to this sub-agent'));
      const quote = el('blockquote', { className: 'peer-turn-answered' }, item.answered);
      quote.setAttribute('data-peer-turn-answered', '');
      quote.setAttribute('data-quoted', '');
      row.appendChild(quote);
      item.items.forEach((childItem, i) => row.appendChild(traceRow(childItem, ts, nestedCtx(ctx, ts, i))));
      const source = el('details', { className: 'spawn-envelope' });
      source.setAttribute('data-peer-turn-source', '');
      source.append(el('summary', {}, 'Inspect parent turn source'), el('pre', {}, JSON.stringify(item.source, null, 2)));
      row.appendChild(source);
      return row;
    }
    case 'nativeClaudeHistory': {
      const row = el('div', { className: 'native-claude-history' });
      row.setAttribute('data-line', '');
      row.setAttribute('data-native-claude-history', '');
      item.items.forEach((childItem, i) => row.appendChild(traceRow(childItem, ts, nestedCtx(ctx, ts, i))));
      const source = el('details', { className: 'spawn-envelope' });
      source.setAttribute('data-claude-history-source', '');
      source.append(el('summary', {}, 'Inspect sub-agent transcript'), el('pre', {}, JSON.stringify(item.source, null, 2)));
      row.appendChild(source);
      return row;
    }
    case 'nativeDelegation': {
      const row = el('div', { className: 'record-with-links' });
      row.setAttribute('data-line', '');
      row.setAttribute('data-native-delegation', item.itemId);
      // Coalesce consecutive delegations only when they identify one exact child.
      if (item.childIds.length === 1) row.setAttribute('data-delegation-child', item.childIds[0]!);
      const count = (item.coalesced ?? 0) + 1;
      row.setAttribute('data-delegation-count', String(count));
      if (item.status !== undefined) row.setAttribute('data-delegation-status', item.status);
      const words = [item.status, count > 1 ? `${count} updates` : undefined].filter(Boolean).join(' · ');
      row.appendChild(recordBubble({
        key: rowUnfoldKey(ctx, ts), title: 'Sub-agents', preview: words,
        detail: JSON.stringify(item.raw, null, 2), quoted: true,
      }));
      const targets = item.childIds.length > 0 ? item.childIds : [undefined];
      for (const childId of targets) {
        // Distinguish links to a named child from links to the Spawned list.
        const label = childId ? childLinkLabel(childId, ctx) : 'Open Spawned list';
        const link = el('button', { className: 'btn btn--sm spawn-child-link' }, label) as HTMLButtonElement;
        link.setAttribute('data-native-spawned-link', '');
        link.setAttribute('aria-label', label);
        if (childId) link.setAttribute('data-open-spawned-child', childId);
        link.disabled = childId ? !ctx.h.onOpenSpawnedChild : !ctx.h.onOpenSpawnedPane;
        link.addEventListener('click', () => childId
          ? ctx.h.onOpenSpawnedChild?.(ctx.modelId, childId) : ctx.h.onOpenSpawnedPane?.(ctx.modelId));
        row.appendChild(link);
      }
      return row;
    }
    case 'nativeActivity': {
      // The delegated task's prompt and result are messages and stay message
      // bubbles; the record of the delegation itself is the bubble above them.
      const row = el('div', { className: 'record-with-links' });
      row.setAttribute('data-line', '');
      row.setAttribute('data-native-activity', item.itemId);
      if (item.status !== undefined) row.setAttribute('data-native-activity-status', item.status);
      row.appendChild(recordBubble({
        key: rowUnfoldKey(ctx, ts),
        title: 'Sub-agents',
        ...(item.status !== undefined ? { preview: item.status } : {}),
        time: clockTime(ts),
        detail: JSON.stringify(item.raw, null, 2), quoted: true,
      }));
      if (item.prompt !== undefined) {
        const prompt = el('div', { className: 'tbubble native-activity-prompt' }, item.prompt);
        prompt.setAttribute('data-native-activity-prompt', '');
        row.appendChild(prompt);
      }
      if (item.result !== undefined) {
        const result = el('div', { className: 'tbubble native-activity-result' }, item.result);
        result.setAttribute('data-native-activity-result', '');
        row.appendChild(result);
      }
      return row;
    }
    case 'text': {
      const isUser = item.role === 'user';
      const row = el('div', { className: `tline ${isUser ? 'is-user' : 'is-model'}` });
      row.setAttribute('data-line', '');
      row.setAttribute('data-role', item.role);
      if (item.author !== undefined) row.setAttribute('data-author', item.author);
      const who = item.author ?? (isUser ? 'You' : 'Model');
      row.appendChild(el('div', { className: 'tlabel' }, `${who} · ${clockTime(ts)}`));
      // Format model replies only. Preserve operator text and parent tasks
      // literally. Keep formatting in the view so record comparisons, including
      // repeated-result detection, still use original text.
      if (!isUser && ctx.display.formatMessages) {
        const bubble = el('div', { className: 'tbubble is-md' });
        const open = ctx.h.onOpenFile;
        const resolved = ctx.pathMessages && ctx.seq !== undefined
          ? resolvedFor(ctx.pathMessages, ctx.modelId, ctx.seq) : new Map<string, string>();
        const opts: MarkdownOptions = {
          ...(open ? { onPath: (path: string) => open(ctx.modelId, path, { kind: 'chat' }) } : {}),
        };
        bubble.appendChild(renderMarkdown(item.text, { ...opts, resolved }));
        if (ctx.seq !== undefined && opts.onPath) messageBubbles.set(bubble, {
          seq: ctx.seq, onPath: opts.onPath, resolved: JSON.stringify([...resolved]),
        });
        row.appendChild(bubble);
      } else {
        row.appendChild(el('div', { className: 'tbubble' }, item.text));
      }
      return row;
    }
    case 'coordinatorMessage': {
      const coordinatorInput = item.direction === 'coordinator-to-resident';
      const sender = coordinatorInput ? item.coordinatorOrigin.coordinatorName : item.senderName;
      const row = el('div', { className: `tline ${coordinatorInput ? 'is-coordinator' : 'is-model'}` });
      row.setAttribute('data-line', '');
      row.setAttribute('data-coordinator-message', item.messageId);
      row.setAttribute('data-coordinator-stage', item.stage);
      row.setAttribute('data-role', coordinatorInput ? 'coordinator' : 'assistant');
      row.setAttribute('aria-label', coordinatorInput
        ? `Message from ${item.coordinatorOrigin.coordinatorName}`
        : `Reply to ${item.coordinatorOrigin.coordinatorName}`);
      row.appendChild(el('div', { className: 'tlabel' }, `${sender} · ${clockTime(ts)}`));
      row.appendChild(el('div', { className: 'tbubble' }, item.text));
      row.appendChild(el('div', { className: 'coordinator-delivery' }, coordinatorStageLabel(item.stage)));
      return row;
    }
    case 'grantPhase': {
      const row = grantBubble(GRANT_PHASE_PREVIEW[item.phase], item.raw, item.reason, ts, ctx);
      row.setAttribute('data-grant-phase', item.phase);
      row.setAttribute('data-grant-operation', item.operationId);
      return row;
    }
    case 'grantOutcome': {
      // An expired request's server reason is never drawn, not even behind the
      // disclosure: the sentence already says what happened.
      const expired = item.outcome === 'expired';
      const { reason: _dropped, ...kept } = (item.raw ?? {}) as Record<string, unknown>;
      const row = grantBubble(
        GRANT_OUTCOME_PREVIEW[item.outcome], expired ? kept : item.raw, expired ? undefined : item.reason, ts, ctx,
      );
      row.setAttribute('data-grant-outcome', item.outcome);
      row.setAttribute('data-grant-operation', item.operationId);
      if (item.outcome === 'effective' && item.revision !== undefined) {
        row.setAttribute('data-grant-effective-revision', item.revision);
      }
      return row;
    }
    case 'tool': {
      const preview = item.summary.startsWith(`${item.name}: `) ? item.summary.slice(item.name.length + 2)
        : item.summary === item.name ? undefined : item.summary;
      const row = recordBubble({
        key: rowUnfoldKey(ctx, ts), title: item.name,
        ...(preview !== undefined ? { preview, previewQuoted: true } : {}), detail: item.detail, quoted: true,
      });
      row.setAttribute('data-line', '');
      row.setAttribute('data-tool', item.name);
      return row;
    }
    // No detail: the withheld answer is not behind a triangle either, so
    // the bubble cannot open onto it.
    case 'moderatedAnswer': {
      const words = WITHHELD_WORDS[item.mode];
      const row = recordBubble({ key: rowUnfoldKey(ctx, ts), title: words.title, preview: words.preview, time: clockTime(ts) });
      row.setAttribute('data-line', '');
      row.setAttribute('data-answer-withheld', item.mode);
      return row;
    }
    case 'result': {
      const row = recordBubble({ key: rowUnfoldKey(ctx, ts), title: RESULT_TITLE, preview: item.text.trim(), previewQuoted: true });
      row.setAttribute('data-line', '');
      row.setAttribute('data-result', '');
      return row;
    }
    case 'spawnOutcome': {
      const row = el('div', { className: 'record-with-links' });
      row.setAttribute('data-line', '');
      row.setAttribute('data-spawn-outcome', item.result);
      const record = JSON.stringify(item.raw, null, 2);
      const bubble = recordBubble({
        key: rowUnfoldKey(ctx, ts), title: SUB_AGENT_TITLE, preview: SPAWN_OUTCOME_PREVIEW[item.result],
        lead: EXPLAIN_LEAD['spawn-outcome'],
        detail: item.reason !== undefined ? `${item.reason}\n\n${record}` : record, quoted: true,
      });
      bubble.setAttribute('data-spawn-envelope-details', '');
      bubble.querySelector('[data-unfold-text]')?.setAttribute('data-spawn-envelope', '');
      row.appendChild(bubble);
      if (item.childId && ctx.h.onOpenSpawnedChild) {
        const label = childLinkLabel(item.childId, ctx);
        const link = el('button', { className: 'btn btn--sm spawn-child-link' }, label) as HTMLButtonElement;
        link.setAttribute('data-open-spawned-child', item.childId);
        link.setAttribute('aria-label', label);
        link.addEventListener('click', () => ctx.h.onOpenSpawnedChild!(ctx.modelId, item.childId!));
        row.appendChild(link);
      }
      return row;
    }
    case 'nativeSourceUnverified': {
      const row = recordBubble({
        key: rowUnfoldKey(ctx, ts), title: 'Sub-agent source unverified', preview: item.diagnostic,
        ...(item.raw !== undefined ? { detail: JSON.stringify(item.raw, null, 2) ?? String(item.raw), quoted: true } : {}),
      });
      row.setAttribute('data-line', '');
      row.setAttribute('data-native-source-unverified', item.eventId);
      row.setAttribute('role', 'note');
      row.querySelector('[data-record-preview]')?.setAttribute('data-native-source-diagnostic', '');
      return row;
    }
    case 'note': {
      const row = recordBubble({
        key: rowUnfoldKey(ctx, ts), title: item.title !== undefined ? NOTE_TITLE[item.title] : RECORD_TITLE, preview: item.text,
        ...(item.quoted ? { previewQuoted: true } : {}),
      });
      row.setAttribute('data-line', '');
      if (item.omittedBytes !== undefined) row.setAttribute('data-omitted-bytes', String(item.omittedBytes));
      return row;
    }
    case 'compaction': {
      const row = recordBubble({
        key: rowUnfoldKey(ctx, ts), title: item.failed ? NOT_COMPACTED_TITLE : COMPACTED_TITLE,
        ...(!item.failed && item.preTokens !== undefined && item.postTokens !== undefined
          ? { preview: compactedPreview(item.preTokens, item.postTokens) } : {}),
        time: clockTime(item.at ?? ts),
        ...compactionDetail(item),
      });
      row.setAttribute('data-line', '');
      row.setAttribute('data-compaction', item.failed ? 'failed' : 'compacted');
      return row;
    }
    // Folded into its compaction before drawing (`foldCompactionSummaries`);
    // a row drawn here would be a second compaction bubble.
    case 'compactionSummary': {
      const row = el('div');
      row.hidden = true;
      return row;
    }
    case 'usageLimit': {
      const row = recordBubble({
        key: rowUnfoldKey(ctx, ts), title: USAGE_LIMIT_TITLE, preview: usageLimitPreview(clockTime(item.resetsAt)),
        lead: EXPLAIN_LEAD['usage-limit'], detail: JSON.stringify(item.record, null, 2), quoted: true,
      });
      row.setAttribute('data-line', '');
      row.setAttribute('data-usage-limit', '');
      return row;
    }
    case 'unjoined': {
      const row = recordBubble({ key: rowUnfoldKey(ctx, ts), title: MESSAGE_TITLE, preview: UNJOINED_PREVIEW });
      row.setAttribute('data-line', '');
      row.setAttribute('data-unjoined', '');
      row.setAttribute('data-omitted-bytes', String(item.omittedBytes));
      return row;
    }
    // Callers should project signals through `drawnItems`. Keep raw output
    // visible if a caller bypasses that projection.
    case 'thinkingSignal':
      return traceRow({ kind: 'raw', text: JSON.stringify(item.raw) }, ts, ctx);
    case 'raw': {
      // A record with no wording names its type beside the title, so two
      // unknown records can be told apart before either is opened.
      const preview = item.label === undefined ? recordTypeWords(item.text) : undefined;
      const d = recordBubble({
        key: rowUnfoldKey(ctx, ts), title: item.label ?? UNKNOWN_RECORD_LABEL,
        ...(preview !== undefined ? { preview, previewQuoted: true } : {}),
        lead: item.lead ?? EXPLAIN_LEAD['unknown-record'], detail: item.detail ?? indentedJson(item.text), quoted: true,
      });
      d.setAttribute('data-line', '');
      d.setAttribute('data-raw', '');
      return d;
    }
    // Use `item.at`, from registry `state_since`, for transition time. The frame
    // timestamp is append time: entries in `marks_owed` from one-shot processes
    // may not be appended until a later daemon restart.
    case 'lifecycle': {
      // A reason this build has no sentence for stays behind the bubble's ▸.
      const row = recordBubble({
        key: rowUnfoldKey(ctx, ts), title: item.label,
        ...previewOf(item.label, item.detail, item.reason),
        time: clockTime(item.at ?? ts),
        ...(item.unmapped !== undefined
          ? { lead: EXPLAIN_LEAD['lifecycle-unmapped'], detail: item.unmapped, quoted: true } : {}),
      });
      row.setAttribute('data-line', '');
      // Expose the unchanged subtype for DOM inspection without parsing labels.
      row.setAttribute('data-lifecycle', item.mark);
      row.setAttribute('data-tone', item.tone);
      if (item.unmapped !== undefined) row.setAttribute('data-lifecycle-unmapped', '');
      if (item.reason !== undefined) row.setAttribute('data-lifecycle-reason', '');
      return row;
    }
    // The harness's own thread start, without `data-lifecycle`, which
    // identifies control-plane transitions rather than harness events.
    case 'sessionStarted': {
      const row = recordBubble({ key: rowUnfoldKey(ctx, ts), title: STARTED_TITLE, preview: clockTime(item.at ?? ts) });
      row.setAttribute('data-line', '');
      row.setAttribute('data-session-started', '');
      return row;
    }
    // Reuse ordinary row rendering for transcript records imported after
    // terminal use. Add machine-readable and visible provenance. Use the
    // transcript timestamp when available: the frame was written at pickup,
    // potentially hours after the recorded exchange.
    case 'imported': {
      const row = traceRow(item.item, item.at ?? ts, ctx);
      row.setAttribute('data-imported', '');
      row.classList.add('is-imported');
      const label = row.querySelector('.tlabel');
      if (label) label.append(IMPORTED_SUFFIX);
      // Explain a prompt left unanswered when the session stopped mid-turn.
      // Use the undelivered-chat shape so it does not resemble a pending reply
      // or an ignored message.
      if (item.unanswered) {
        const mark = el('div', { className: 'chat-record' });
        mark.setAttribute('data-unanswered', '');
        mark.appendChild(el('span', {}, 'Never answered. The resident was stopped.'));
        row.appendChild(mark);
      }
      return row;
    }
    // Transcript timestamps reconstruct held-period boundaries. Keep them
    // off `data-lifecycle`: inferred boundaries must remain distinct from
    // transitions recorded by the control plane.
    case 'importedBoundary': {
      const row = recordBubble({
        key: rowUnfoldKey(ctx, ts), title: item.label,
        ...previewOf(item.label, item.detail, item.reason), time: clockTime(item.at ?? ts),
      });
      row.setAttribute('data-line', '');
      row.setAttribute('data-imported', '');
      row.setAttribute('data-imported-boundary', item.boundary);
      if (item.reason !== undefined) row.setAttribute('data-imported-reason', '');
      return row;
    }
    case 'approval':
      return approvalRow(item, ts, ctx.h, {
        modelId: ctx.modelId,
        stateWord: ctx.stateWord,
        // Use the recorded outcome, not this device's decision. Another device
        // or expiry can resolve the request. Preserve the outcome word for the
        // card's reason-specific explanation.
        settled: ctx.settled.get(item.requestId) ?? null,
        ...(ctx.approvals?.get(item.requestId) ? { status: ctx.approvals.get(item.requestId)! } : {}),
        ...(ctx.chosen.get(item.requestId) ? { chosen: ctx.chosen.get(item.requestId)! } : {}),
        ...(ctx.typed?.get(item.requestId) ? { typed: ctx.typed.get(item.requestId)! } : {}),
      });
    case 'approvalResolved':
      return approvalResolvedRow(item, ts, ctx.offeredRule.has(item.requestId), ctx.cards?.has(item.requestId) === true);
    // Shim failures, including dropped spool records, harness startup,
    // unsupported requests or unavailable approval transport. Keep
    // `data-failure` separate from `data-lifecycle` because these records do
    // not establish a lifecycle change. Occurrence-specific evidence, such as
    // a binary name or errno, stays behind the ▸; a failure without it has none.
    case 'failure': {
      const lead = failureLead(item.subtype);
      const row = recordBubble({
        key: rowUnfoldKey(ctx, ts), title: item.label, ...previewOf(item.label, item.detail),
        // The shim supplies no event timestamp, so use the frame timestamp.
        time: clockTime(ts),
        ...(item.reason !== undefined
          ? { ...(lead !== '' ? { lead } : {}), detail: item.reason, quoted: true } : {}),
      });
      row.setAttribute('data-line', '');
      row.setAttribute('data-failure', item.subtype);
      return row;
    }
  }
}

/** What a compaction's bubble opens to: its facts, then the summary it
 * continues from; a failed one's record. Nothing to open, no ▸. */
function compactionDetail(
  item: Extract<TraceItem, { kind: 'compaction' }>,
): { lead?: string; detail?: string; quoted?: boolean } {
  if (item.failed) {
    return { lead: EXPLAIN_LEAD['compaction-failed'], detail: JSON.stringify(item.record, null, 2), quoted: true };
  }
  const facts = [
    item.trigger !== undefined ? `${COMPACTION_FACT.trigger}: ${item.trigger}` : undefined,
    item.preTokens !== undefined ? `${COMPACTION_FACT.before}: ${tokenCount(item.preTokens)}` : undefined,
    item.postTokens !== undefined ? `${COMPACTION_FACT.after}: ${tokenCount(item.postTokens)}` : undefined,
    item.durationMs !== undefined ? `${COMPACTION_FACT.took}: ${tookSeconds(item.durationMs)}` : undefined,
  ].filter((line): line is string => line !== undefined).join('\n');
  // The facts are the app's words; the summary is the harness's own text.
  // Drawn as lead and detail they read as before: facts, a blank line, the summary.
  const summary = item.summary ?? '';
  if (summary === '') return facts !== '' ? { detail: facts } : {};
  return { ...(facts !== '' ? { lead: facts } : {}), detail: summary, quoted: true };
}

/** The key of a disclosure drawn in a trace row: the row's identity in the
 *  tail, or its timestamp for a row drawn outside one. */
function rowUnfoldKey(ctx: TraceContext, ts: number): string {
  return `trace:${ctx.modelId}:${ctx.rowKey ?? ts}`;
}

/** A row drawn inside another row gets a key of its own. */
function nestedCtx(ctx: TraceContext, ts: number, i: number): TraceContext {
  return { ...ctx, rowKey: `${ctx.rowKey ?? ts}/${i}` };
}

function indentedJson(text: string): string {
  try {
    return JSON.stringify(JSON.parse(text), null, 2);
  } catch {
    return text;
  }
}

/** Name the target child, falling back to its id, to distinguish child links
 *  from generic navigation to the Spawned list. */
function childLinkLabel(childId: string, ctx: TraceContext): string {
  return `Open ${ctx.childNames?.get(childId) ?? childId}`;
}

export interface TraceContext {
  modelId: string;
  seq?: number;
  /** The tail row's `data-key`. A disclosure in the row is keyed by it, so
   *  its open state survives a full rebuild of the tail. */
  rowKey?: string;
  pathMessages?: PathMessageCache;
  h: Handlers;
  /** Name immediate-child links from the activity map. Fall back to ids when
   *  the map is unavailable. */
  childNames?: ReadonlyMap<string, string>;
  /** The state field keeps the lifecycle word for approval eligibility and explanation:
   *  `unreachable` differs from a confirmed end. */
  stateWord: string;
  /** Recorded outcomes by request id. Absence means no recorded outcome,
   *  though resident state may still prevent answering. */
  settled: Map<string, ApprovalOutcome>;
  /** Derive offered-rule ids from requests, not resolutions: a plain Allow
   *  without an offer and an Allow whose rule was dropped have the same
   *  resolution flag. This prevents unsaved-rule warnings on cards with no offer. */
  offeredRule: Set<string>;
  /** Request ids whose card is drawn in the same tail. Its closed line says
   *  the outcome, so the footnote carries only what the card does not. */
  cards?: ReadonlySet<string>;
  /** Local decision-request status, distinct from recorded outcomes. */
  approvals?: Map<string, ApprovalStatus>;
  /** The chosen map preserves multi-select choices by request id across tail rebuilds. */
  chosen: Map<string, Set<string>>;
  /** The typed map preserves typed answers, including irrecoverable pasted tokens, across tail
   *  rebuilds. Key by request id and question position because question text
   *  need not be unique. Optional for single-row callers, but both tail paths
   *  supply it explicitly. */
  typed?: Map<string, Map<number, string>>;
  display: DisplayPrefs;
}

/** Quote enough of a send to identify it while keeping unknown-delivery status
 *  short on a phone. Count Unicode code points. */
export const UNKNOWN_QUOTE_CHARS = 40;

export function quotedWords(text: string): string {
  const words = text.replace(/\s+/g, ' ').trim();
  const chars = Array.from(words);
  return chars.length > UNKNOWN_QUOTE_CHARS ? `${chars.slice(0, UNKNOWN_QUOTE_CHARS).join('').trimEnd()}…` : words;
}

// Distinguish an undelivered outgoing bubble from a delivered message or a
// model still thinking. The caller restores actionable text to the composer
// through `restoreUndeliveredDraft`. Unknown receipt status uses a grey line
// instead.
export function chatFailureRow(status: ChatStatus): HTMLElement {
  // Missing receipts do not prove non-delivery. Avoid red or a duplicate bubble,
  // which would imply failure or look like a second sent message.
  if (status.unknown) {
    const row = el('div', { className: 'chat-unknown' });
    row.setAttribute('data-line', '');
    row.setAttribute('data-chat-status', 'unknown');
    // Quote the message to identify its send regardless of whether it arrived.
    row.appendChild(el('span', {}, `Delivery unknown: "${quotedWords(status.text)}"`));
    return row;
  }
  const row = el('div', { className: 'tline is-user is-undelivered' });
  row.setAttribute('data-line', '');
  row.setAttribute('data-role', 'user');
  row.setAttribute('data-chat-status', 'undelivered');
  row.appendChild(el('div', { className: 'tbubble' }, status.text));
  const mark = el('div', { className: 'chat-fail' });
  mark.appendChild(crossIcon());
  // A reason with no sentence stays behind a disclosure; the tail moves the
  // dismiss button in after it.
  const worded = undeliveredLine(status.reason);
  mark.appendChild(worded.detail !== undefined
    ? unfold({
      key: `chat:${status.nonce}`, message: worded.line,
      lead: EXPLAIN_LEAD.undelivered, detail: worded.detail, quoted: true,
    })
    : el('span', {}, worded.line));
  row.appendChild(mark);
  return row;
}

/** The live and history modes share one screen shell so stop/resume changes
 *  do not rebuild the composer. Keep unreachable distinct from confirmed
 *  `stopped` or `handed-off`. This coarse mode drives composer and divider
 *  presentation. Action controls require the full `stateWord` instead. */
export type SessionMode = 'running' | 'stopped' | 'unreachable';

export interface SessionState {
  mode: SessionMode;
  link?: ConversationLink;
  /** The app owns this cache. Views note drawn messages, the model records
   *  requests, and the app sends them. */
  pathMessages?: PathMessageCache;
  bulkRemoval?: BulkRemovalState;
  bulkConnected?: boolean;
  /** The model list includes descendants when deciding whether parent removal stays disabled. */
  allModels?: readonly ActivityRow[];
  pane?: 'conversation' | 'spawned';
  /** Override folder naming for rows such as the unidentified channel, which
   *  has no resident folder. */
  title?: string;
  spawnedPaneAvailable?: boolean;
  spawnedPane?: {
    children: readonly ActivityRow[];
    finished?: {
      total: number;
      failed: number;
      topId: string;
      phase: 'idle' | 'walking' | 'complete';
      rows: readonly ActivityRow[];
      next?: string;
    };
    /** The unidentified flag shows the row only when the owner's channel contains records. */
    unidentified: boolean;
  };
  native?: {
    nativeState?: string;
    nativeGeneration?: number;
    executionScope: string;
    cooperativeCancelMeasured: boolean;
    controls: NativeControls;
    cancellation?: NativeCancellationStatus;
    owner: { id: string; name: string; scope: string } | null;
  };
  backTarget?: 'workspaces' | 'spawned' | 'conversation';
  /** The state field preserves the reported lifecycle word, including unknown values, for
   *  action controls. Coarse `mode` cannot distinguish all lifecycle states,
   *  including `stopped` from `handed-off`. */
  stateWord: string;
  /** The stopping flag shares the row's per-publication stop overlay with the header so they
   *  agree while a kill is in progress, independently of lifecycle state.
   *  Omit when no activity row has arrived, including immediately after launch.
   *  The pill defaults an absent flag to false. */
  stopping?: boolean;
  frames: readonly Frame[];
  /** The coordinator message map holds folded stages by stable message id so older trace replay cannot
   *  regress harness acceptance to transport acceptance. */
  coordinatorMessages?: ReadonlyMap<string, CoordinatorProjection>;
  stop: StopStatus | null;
  resume: ResumeStatus | null;
  /** Latest unknown or undelivered send. Null before any send, while a fresh
   *  send awaits its receipt, or after confirmed delivery. */
  chat: ChatStatus | null;
  /** Local approval-request status by request id, separate from trace outcomes. */
  approvals?: Map<string, ApprovalStatus>;
  /** Initialize a fresh composer's draft. Mode changes retain the existing input. */
  draft?: string;
  /** The directory field shows the activity row's working directory once in the header, not per turn. */
  dir?: string;
  /** The projection decides removal eligibility. Views must not infer ancestry
   *  or lifecycle policy. */
  canRemove?: boolean;
  /** The removal state shares outcomes, pending nonce and disarm rules with the workspace confirmation. */
  removal?: ListView;
  /** Supply the session's harness to trace parsing: Claude record and Codex
   *  item `type` vocabularies overlap, so individual records cannot identify it.
   *  Omission defaults to `claude-code`, matching the wire, including before
   *  the activity row arrives. */
  harness?: Harness;
  /** Supply `reportedHarnessModel` to both title and pending-arrow logic.
   *  It prefers the activity row and falls back to Claude trace capture. Their
   *  different latencies could otherwise clear an arrow beside an old title.
   *  Explain missing reports in words rather than leaving a blank. */
  harnessModel?: string;
  /** Qualify the banner model when its provider differs from the harness vendor. */
  provider?: Provider;
  /** The `pendingHarnessModel` projection shows an arrow for `pending` or
   *  acknowledged `accepted` switches until the report changes from the tap-time
   *  baseline. Do not compare the requested alias with the reported model id. */
  switchingTo?: string;
  modelPickerOpen?: boolean;
  harnessModelSwitch?: HarnessModelSwitch;
  /** Before the activity row arrives, context usage is unknown. The gauge
   *  shows a dash and its sheet explains missing reports. */
  row?: ModelRow;
  compactOpen?: boolean;
  compact?: CompactStatus;
  /** Preferences stay on the phone. Omission uses defaults. */
  display?: DisplayPrefs;
}

/** A write access bubble: the phase or outcome beside the title, then a
 * reason with a sentence; the record behind the ▸, with a reason that has no
 * sentence added to it. */
function grantBubble(
  preview: string, raw: unknown, reason: string | undefined, ts: number, ctx: TraceContext,
): HTMLElement {
  const mapped = reason === undefined ? undefined : Object.prototype.hasOwnProperty.call(GRANT_REASON_SENTENCE, reason)
    ? GRANT_REASON_SENTENCE[reason] : undefined;
  const record = JSON.stringify(raw, null, 2);
  const row = recordBubble({
    key: rowUnfoldKey(ctx, ts), title: WRITE_ACCESS_TITLE,
    preview: mapped !== undefined ? `${preview} ${mapped}` : preview,
    time: clockTime(ts),
    lead: EXPLAIN_LEAD['write-access-row'],
    detail: reason !== undefined && mapped === undefined ? `${record}\n\n${reason}` : record, quoted: true,
  });
  row.setAttribute('data-line', '');
  if (mapped !== undefined) row.setAttribute('data-grant-reason', '');
  return row;
}

/** The preview of a former mark: its lines joined, less a first sentence
 * that restates the title. */
function previewOf(title: string, ...lines: (string | undefined)[]): { preview?: string } {
  const preview = recordPreview(title, lines.filter((l) => l !== undefined && l !== '').join(' '));
  return preview !== undefined ? { preview } : {};
}

/** "type/subtype" of a record's compact JSON, the words that tell one
 * unknown record from another. */
function recordTypeWords(text: string): string | undefined {
  try {
    const rec = JSON.parse(text) as unknown;
    if (rec === null || typeof rec !== 'object' || Array.isArray(rec)) return undefined;
    const r = rec as Record<string, unknown>;
    const words = [r.type, r.subtype].filter((w): w is string => typeof w === 'string' && w !== '');
    return words.length > 0 ? words.join('/') : undefined;
  } catch {
    return undefined;
  }
}

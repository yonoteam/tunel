import type { CompactStatus, HarnessModelSwitch } from '../model/types.js';
import type { BulkRemovalState } from '../model/bulk-removal.js';
import { el, clockTime } from './parts.js';
import { approvalRow, approvalResolvedRow } from './approval.js';
import type {
  Handlers, Harness, StopStatus, ResumeStatus, ChatStatus, ApprovalStatus, ListView, ModelRow, Provider,} from './types.js';
import type { Frame } from '../wire.js';
import type {
  ActivityRow, CoordinatorProjection, NativeCancellationStatus, NativeControls,
} from '../model/types.js';
import type { ApprovalOutcome, TraceItem } from '../trace.js';
import type { DisplayPrefs } from '../store.js';
import { pathCandidates, renderMarkdown, upgradeMarkdownPaths, type MarkdownOptions } from './markdown.js';
import { noteMessage, resolvedFor, type PathMessageCache } from '../model/path-links.js';
import { SANDBOX_UNAVAILABLE_SENTENCE } from '../model/refusals.js';

const messageBubbles = new WeakMap<Element, { seq: number; onPath: (path: string) => void; resolved: string }>();

/** Collect all text blocks' candidates under the frame sequence, including
 *  nested native and imported items. */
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

const SVG_NS = 'http://www.w3.org/2000/svg';

/** The path icon helper uses the SVG namespace. The HTML `el` helper cannot create rendering SVG nodes. */
export function pathIcon(paths: string[], className = 'i'): SVGElement {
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
export const triIcon = () => pathIcon(['M9 5l7 7-7 7'], 'i tri');
// Point right for sending. A left-pointing apex was read as Reply at thumb size.
export const sendIcon = () => pathIcon(['M19 12l-14-7 5 7-5 7z'], 'i');
// Share the halt icon with stop and resume banners in `session-status.ts`.
export const crossIcon = () => pathIcon(['M6 6l12 12M18 6L6 18']);

/** The composer row limit preserves space for the conversation. */
export const COMPOSER_MAX_ROWS = 4;

/** The gap page size matches the opening tail size for a predictable history increment. Load from
 *  the newest end of the gap, adjacent to displayed records. The other gap
 *  action omits a limit to request the whole missing span. */
export const GAP_PAGE = 100;

/** The stage labels share delivery wording between initial rows and in-place stage updates. */
const COORDINATOR_STAGE_LABEL: Record<string, string> = {
  pending: 'Waiting to send',
  'transport-accepted': 'Sent',
  'harness-accepted': 'Received',
  delivered: 'Delivered',
  refused: 'Refused',
  unknown: 'Delivery outcome unknown',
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
 *  Full rebuilds, including gap or lifecycle changes, require the caller to
 *  restore it by frame sequence (`data-key`), not shifting row position.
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
      row.appendChild(el('div', { className: 'eyebrow' }, 'Parent · in reply to this agent'));
      const quote = el('blockquote', { className: 'peer-turn-answered' }, item.answered);
      quote.setAttribute('data-peer-turn-answered', '');
      row.appendChild(quote);
      for (const childItem of item.items) row.appendChild(traceRow(childItem, ts, ctx));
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
      for (const childItem of item.items) row.appendChild(traceRow(childItem, ts, ctx));
      const source = el('details', { className: 'spawn-envelope' });
      source.setAttribute('data-claude-history-source', '');
      source.append(el('summary', {}, 'Inspect child transcript source'), el('pre', {}, JSON.stringify(item.source, null, 2)));
      row.appendChild(source);
      return row;
    }
    case 'nativeDelegation': {
      const row = el('div', { className: 'native-delegation' });
      row.setAttribute('data-line', '');
      row.setAttribute('data-native-delegation', item.itemId);
      // Coalesce consecutive delegations only when they identify one exact child.
      if (item.childIds.length === 1) row.setAttribute('data-delegation-child', item.childIds[0]!);
      const count = (item.coalesced ?? 0) + 1;
      row.setAttribute('data-delegation-count', String(count));
      if (item.status !== undefined) row.setAttribute('data-delegation-status', item.status);
      if (item.status !== undefined || count > 1) {
        const words = [item.status, count > 1 ? `${count} updates` : undefined].filter(Boolean).join(' · ');
        row.appendChild(el('div', { className: 'eyebrow' }, `Delegation · ${words}`));
      }
      const targets = item.childIds.length > 0 ? item.childIds : [undefined];
      for (const childId of targets) {
        // Distinguish links to a named child from links to the Spawned list.
        const label = childId ? childLinkLabel(childId, ctx) : 'Open Spawned list';
        const link = el('button', { className: 'btn btn--sm spawn-child-link' }, label) as HTMLButtonElement;
        link.setAttribute('data-native-spawned-link', '');
        link.setAttribute('aria-label', label);
        link.style.minHeight = '44px';
        if (childId) link.setAttribute('data-open-spawned-child', childId);
        link.disabled = childId ? !ctx.h.onOpenSpawnedChild : !ctx.h.onOpenSpawnedPane;
        link.addEventListener('click', () => childId
          ? ctx.h.onOpenSpawnedChild?.(ctx.modelId, childId) : ctx.h.onOpenSpawnedPane?.(ctx.modelId));
        row.appendChild(link);
      }
      const raw = el('details', { className: 'spawn-envelope' }) as HTMLDetailsElement;
      raw.append(el('summary', {}, 'Inspect native delegation'), el('pre', {}, JSON.stringify(item.raw, null, 2)));
      row.appendChild(raw);
      return row;
    }
    case 'nativeActivity': {
      const row = el('div', { className: 'native-activity' });
      row.setAttribute('data-line', '');
      row.setAttribute('data-native-activity', item.itemId);
      if (item.status !== undefined) row.setAttribute('data-native-activity-status', item.status);
      const words = [item.activity === 'collabAgentToolCall' ? 'Delegated task' : 'Delegation', item.status]
        .filter(Boolean).join(' · ');
      row.appendChild(el('div', { className: 'eyebrow' }, `${words} · ${clockTime(ts)}`));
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
      const raw = el('details', { className: 'spawn-envelope' }) as HTMLDetailsElement;
      raw.append(el('summary', {}, 'Inspect delegation detail'), el('pre', {}, JSON.stringify(item.raw, null, 2)));
      row.appendChild(raw);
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
        const open = ctx.h.onOpenPathLink;
        const resolved = ctx.pathMessages && ctx.seq !== undefined
          ? resolvedFor(ctx.pathMessages, ctx.modelId, ctx.seq) : new Map<string, string>();
        const opts: MarkdownOptions = {
          ...(open ? { onPath: (path: string) => open(ctx.modelId, path) } : {}),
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
      const messages: Record<typeof item.phase, string> = {
        'approved-desired': 'Requested authority is approved as desired state; it is not effective yet.',
        'stopping-old': 'Stopping the session before restarting it with the requested authority.',
        'starting-new': 'Restarting the session with the requested authority.',
        'awaiting-registration': 'authority outcome unknown — matching authority registration is not recorded.',
        'rolling-back': 'Rollback is in progress; the requested authority is not confirmed effective.',
        failed: 'The write-grant reconfiguration failed; no success is established.',
      };
      const row = el('div', { className: 'grant-status' });
      row.setAttribute('data-line', '');
      row.setAttribute('data-grant-phase', item.phase);
      row.setAttribute('data-grant-operation', item.operationId);
      row.appendChild(el('div', { className: 'eyebrow' }, `Write-grant phase · ${item.phase} · ${clockTime(ts)}`));
      const copy = el('div', { className: 'grant-status-copy' }, messages[item.phase]);
      copy.setAttribute('data-grant-phase-copy', '');
      row.appendChild(copy);
      if (item.reason !== undefined) row.appendChild(grantReason(item.reason));
      const evidence = el('details', { className: 'grant-envelope' }) as HTMLDetailsElement;
      evidence.appendChild(el('summary', {}, 'Inspect write-grant status'));
      evidence.appendChild(el('pre', {}, JSON.stringify(item.raw, null, 2)));
      row.appendChild(evidence);
      return row;
    }
    case 'grantOutcome': {
      const row = el('div', { className: 'grant-status' });
      row.setAttribute('data-line', '');
      row.setAttribute('data-grant-outcome', item.outcome);
      row.setAttribute('data-grant-operation', item.operationId);
      row.appendChild(el('div', { className: 'eyebrow' }, `Write-grant outcome · ${item.outcome} · ${clockTime(ts)}`));
      if (item.outcome === 'effective' && item.revision !== undefined) {
        const copy = el('div', { className: 'grant-status-copy' },
          `Registered effective authority revision: ${item.revision}.`);
        copy.setAttribute('data-grant-effective-revision', item.revision);
        row.appendChild(copy);
      } else if (item.outcome === 'expired') {
        row.appendChild(el('div', { className: 'grant-status-copy' },
          'No approval was received; no authority changed.'));
      } else {
        row.appendChild(el('div', { className: 'grant-status-copy' }, `Write-grant outcome: ${item.outcome}.`));
      }
      if (item.reason !== undefined) row.appendChild(grantReason(item.reason));
      const evidence = el('details', { className: 'grant-envelope' }) as HTMLDetailsElement;
      evidence.appendChild(el('summary', {}, 'Inspect write-grant status'));
      evidence.appendChild(el('pre', {}, JSON.stringify(item.raw, null, 2)));
      row.appendChild(evidence);
      return row;
    }
    case 'tool': {
      const d = el('details', { className: 'tool' }) as HTMLDetailsElement;
      d.setAttribute('data-line', '');
      d.setAttribute('data-tool', item.name);
      const summary = el('summary');
      // Keep flex on a child: applying it to summary removes its native marker.
      const row = el('div', { className: 'toolrow' });
      row.appendChild(triIcon());
      row.appendChild(el('span', { className: 'toolname' }, item.name));
      // Accent the tool name separately while preserving the complete summary text.
      const rest = item.summary.startsWith(item.name) ? item.summary.slice(item.name.length) : `: ${item.summary}`;
      if (rest) row.appendChild(document.createTextNode(rest));
      summary.appendChild(row);
      d.append(summary, el('pre', {}, item.detail));
      return d;
    }
    case 'result': {
      const row = el('div', { className: 'tresult' }, item.text);
      row.setAttribute('data-line', '');
      row.setAttribute('data-result', '');
      return row;
    }
    case 'spawnOutcome': {
      const row = el('div', { className: 'spawn-outcome' });
      row.setAttribute('data-line', '');
      row.setAttribute('data-spawn-outcome', item.result);
      row.appendChild(el('div', { className: 'tlabel' }, `Spawn outcome · ${item.result}`));
      if (item.childId && ctx.h.onOpenSpawnedChild) {
        const label = childLinkLabel(item.childId, ctx);
        const link = el('button', { className: 'btn btn--sm spawn-child-link' }, label) as HTMLButtonElement;
        link.setAttribute('data-open-spawned-child', item.childId);
        link.setAttribute('aria-label', label);
        link.style.minHeight = '44px';
        link.addEventListener('click', () => ctx.h.onOpenSpawnedChild!(ctx.modelId, item.childId!));
        row.appendChild(link);
      }
      if (item.reason !== undefined) row.appendChild(el('div', { className: 'lifemark-said' }, item.reason));
      const raw = el('details', { className: 'spawn-envelope' }) as HTMLDetailsElement;
      raw.setAttribute('data-spawn-envelope-details', '');
      raw.appendChild(el('summary', {}, 'Inspect raw spawn outcome'));
      const evidence = el('pre', {}, JSON.stringify(item.raw, null, 2));
      evidence.setAttribute('data-spawn-envelope', '');
      raw.appendChild(evidence);
      row.appendChild(raw);
      return row;
    }
    case 'nativeSourceUnverified': {
      const row = el('aside', { className: 'native-source-unverified' });
      row.setAttribute('data-line', '');
      row.setAttribute('data-native-source-unverified', item.eventId);
      row.setAttribute('role', 'note');
      row.appendChild(el('div', { className: 'tlabel' }, 'Native source unverified'));
      const diagnostic = el('p', {}, item.diagnostic);
      diagnostic.setAttribute('data-native-source-diagnostic', '');
      row.appendChild(diagnostic);
      if (item.raw !== undefined) {
        const evidence = el('details', { className: 'native-source-evidence' }) as HTMLDetailsElement;
        evidence.appendChild(el('summary', {}, 'Inspect raw native request'));
        evidence.appendChild(el('pre', {}, JSON.stringify(item.raw, null, 2) ?? String(item.raw)));
        row.appendChild(evidence);
      }
      return row;
    }
    case 'note': {
      const row = el('div', { className: 'tline is-note' });
      row.setAttribute('data-line', '');
      row.appendChild(el('div', { className: 'tbubble' }, item.text));
      if (item.omittedBytes !== undefined) row.setAttribute('data-omitted-bytes', String(item.omittedBytes));
      return row;
    }
    // Callers should project signals through `drawnItems`. Keep raw output
    // visible if a caller bypasses that projection.
    case 'thinkingSignal':
      return traceRow({ kind: 'raw', text: JSON.stringify(item.raw) }, ts, ctx);
    case 'raw': {
      const d = el('details', { className: 'tool' }) as HTMLDetailsElement;
      d.setAttribute('data-line', '');
      d.setAttribute('data-raw', '');
      const summary = el('summary');
      const row = el('div', { className: 'toolrow' });
      row.appendChild(triIcon());
      row.appendChild(el('span', { className: 'toolname' }, item.label ?? 'unrecognised record'));
      summary.appendChild(row);
      d.append(summary, el('pre', {}, item.text));
      return d;
    }
    // Draw lifecycle transitions as conversation boundaries, like gaps, rather
    // than message bubbles: no participant said them. Include a label, timestamp
    // and filled/live or hollow/non-live dot as well as the dividing rule.
    // Use `item.at`, from registry `state_since`, for transition time. The frame
    // timestamp is append time: entries in `marks_owed` from one-shot processes
    // may not be appended until a later daemon restart.
    case 'lifecycle': {
      const row = el('div', { className: `lifemark is-${item.tone}` });
      row.setAttribute('data-line', '');
      // Expose the unchanged subtype for DOM inspection without parsing labels.
      row.setAttribute('data-lifecycle', item.mark);
      const line = el('div', { className: 'lifemark-line' });
      line.appendChild(el('span', { className: 'rule' }));
      line.appendChild(el('span', { className: `dot${item.tone === 'live' ? '' : ' is-hollow'}` }));
      line.appendChild(el('span', { className: 'eyebrow' }, `${item.label} · ${clockTime(item.at ?? ts)}`));
      line.appendChild(el('span', { className: 'rule' }));
      row.appendChild(line);
      if (item.detail !== undefined) {
        row.appendChild(el('div', { className: 'lifemark-said' }, item.detail));
      }
      // Preserve the server's reason for failures such as an unconnected launch
      // or unconfirmed handover. It is the operator's explanation of that transition.
      if (item.reason !== undefined) {
        const why = el('div', { className: 'lifemark-said' }, item.reason);
        why.setAttribute('data-lifecycle-reason', '');
        row.appendChild(why);
      }
      return row;
    }
    // Render harness thread start as a boundary without `data-lifecycle`, which
    // identifies control-plane transitions rather than harness events.
    case 'sessionStarted': {
      const row = el('div', { className: 'lifemark is-live' });
      row.setAttribute('data-line', '');
      row.setAttribute('data-session-started', '');
      const line = el('div', { className: 'lifemark-line' });
      line.appendChild(el('span', { className: 'rule' }));
      line.appendChild(el('span', { className: 'dot' }));
      line.appendChild(el('span', { className: 'eyebrow' }, `Session started · ${clockTime(item.at ?? ts)}`));
      line.appendChild(el('span', { className: 'rule' }));
      row.appendChild(line);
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
      if (label) label.append(' · from the terminal');
      // Explain a prompt left unanswered when the session stopped mid-turn.
      // Use the undelivered-chat shape so it does not resemble a pending reply
      // or an ignored message.
      if (item.unanswered) {
        const mark = el('div', { className: 'chat-fail' });
        mark.setAttribute('data-unanswered', '');
        mark.appendChild(crossIcon());
        mark.appendChild(el('span', {}, 'Never answered — the session was stopped'));
        row.appendChild(mark);
      }
      return row;
    }
    // Transcript timestamps reconstruct held-period boundaries. Use the boundary
    // shape but not `data-lifecycle`: inferred boundaries must remain distinct
    // from transitions recorded by the control plane.
    case 'importedBoundary': {
      const row = el('div', { className: 'lifemark is-imported' });
      row.setAttribute('data-line', '');
      row.setAttribute('data-imported', '');
      row.setAttribute('data-imported-boundary', item.boundary);
      const line = el('div', { className: 'lifemark-line' });
      line.appendChild(el('span', { className: 'rule' }));
      line.appendChild(el('span', { className: 'dot is-hollow' }));
      line.appendChild(
        el('span', { className: 'eyebrow' }, `${item.label} · ${clockTime(item.at ?? ts)}`),
      );
      line.appendChild(el('span', { className: 'rule' }));
      row.appendChild(line);
      if (item.detail !== undefined) {
        row.appendChild(el('div', { className: 'lifemark-said' }, item.detail));
      }
      if (item.reason !== undefined) {
        const why = el('div', { className: 'lifemark-said' }, item.reason);
        why.setAttribute('data-imported-reason', '');
        row.appendChild(why);
      }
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
      return approvalResolvedRow(item, ts, ctx.offeredRule.has(item.requestId));
    // Explain shim failures, including dropped spool records, harness startup,
    // unsupported requests or unavailable approval transport. Use a rule rather
    // than a participant's bubble. Keep `data-failure` separate from
    // `data-lifecycle` because these records do not establish a lifecycle change.
    // Do not imply live or stopped state. Reserve the alarm tone for `lost`,
    // which requires inspecting the machine.
    case 'failure': {
      const row = el('div', { className: 'lifemark is-failure' });
      row.setAttribute('data-line', '');
      row.setAttribute('data-failure', item.subtype);
      const line = el('div', { className: 'lifemark-line' });
      line.appendChild(el('span', { className: 'rule' }));
      line.appendChild(el('span', { className: 'dot is-hollow' }));
      // The shim supplies no event timestamp, so use the frame timestamp.
      line.appendChild(el('span', { className: 'eyebrow' }, `${item.label} · ${clockTime(ts)}`));
      line.appendChild(el('span', { className: 'rule' }));
      row.appendChild(line);
      row.appendChild(el('div', { className: 'lifemark-said' }, item.detail));
      // Add occurrence-specific evidence, such as a binary name or errno,
      // below the fixed failure explanation.
      if (item.reason !== undefined) {
        const why = el('div', { className: 'lifemark-said' }, item.reason);
        why.setAttribute('data-failure-reason', '');
        row.appendChild(why);
      }
      return row;
    }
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
// instead. The tail owns redraw decisions in `refreshTail`.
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
  mark.appendChild(el('span', {}, `Not delivered — ${status.reason}`));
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
    gap: { count: number } | null;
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
  frames: Frame[];
  /** The coordinator message map holds folded stages by stable message id so older trace replay cannot
   *  regress harness acceptance to transport acceptance. */
  coordinatorMessages?: ReadonlyMap<string, CoordinatorProjection>;
  gap: { count: number } | null;
  stop: StopStatus | null;
  resume: ResumeStatus | null;
  /** Latest unknown or undelivered send. Null before any send, while a fresh
   *  send awaits its receipt, or after confirmed delivery. */
  chat: ChatStatus | null;
  /** Local approval-request status by request id, separate from trace outcomes. */
  approvals?: Map<string, ApprovalStatus>;
  /** Initialize a fresh composer's draft. Mode changes retain the existing input. */
  draft?: string;
  /** The row's `last_activity`, used in stopped mode. */
  stoppedAt?: number;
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

/** Style the actionable sandbox instruction as row text. Other server reasons
 *  remain quieter monospace evidence. */
function grantReason(text: string): HTMLElement {
  const className = text === SANDBOX_UNAVAILABLE_SENTENCE ? 'grant-status-copy' : 'grant-status-reason';
  const reason = el('div', { className }, text);
  reason.setAttribute('data-grant-reason', '');
  return reason;
}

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

/** One frame can hold several text blocks. Note their candidates together,
 *  preserving the frame's own sequence as identity. */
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

/** Upgrade only candidates whose per-message map changed. Keep all unrelated
 *  Markdown nodes, including scrollers and already-resolved buttons. */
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

/** A minimal inline icon, built with the SVG namespace directly — matching
 *  the pattern the other view modules use, since `el()` (which calls
 *  `document.createElement`) produces an unknown, non-rendering element for
 *  an SVG tag name. */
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
// Points the way the message goes. The mirror of what the prototype carried:
// apex at x=5 with the notch to its right is a *reply* arrow, which nobody
// caught at mock size and everybody read wrong at thumb size.
export const sendIcon = () => pathIcon(['M19 12l-14-7 5 7-5 7z'], 'i');
// The "not delivered" mark's icon, and the halt icon shared by the stop and
// resume banners in `session-status.ts` — exported so that module can use it
// without duplicating the shape.
export const crossIcon = () => pathIcon(['M6 6l12 12M18 6L6 18']);

/** How tall the composer is allowed to get before it scrolls within itself.
 *  Past this the trace loses more of the screen than the message is worth. */
export const COMPOSER_MAX_ROWS = 4;

/** How many more records the gap marker's first choice asks for.
 *
 *  The same size as the tail a session opens with, so "more" is another
 *  helping of what is already on screen rather than an amount the reader has
 *  to guess at. The connection takes them from the newest end of the gap, next
 *  to what is being read. The second choice passes no limit at all and takes
 *  the whole span, however large. */
export const GAP_PAGE = 100;

/** What a coordinator message's delivery line says for a stage. Shared by
 *  the row as it is first drawn and by the splice path, which updates a row
 *  already on screen when a later stage of the same message arrives — one
 *  table, so the two cannot word a stage differently. */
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

/** Moves a coordinator message row already on screen to `stage`, in place. */
export function restageCoordinatorRow(row: Element, stage: string): void {
  row.setAttribute('data-coordinator-stage', stage);
  const line = row.querySelector(':scope > .coordinator-delivery');
  if (line) line.textContent = coordinatorStageLabel(stage);
}

/** One row per trace item. Tool calls use `<details>`, so a disclosure the
 *  user expanded lives on that DOM node's own `open` property rather than in
 *  this module's state — and a rebuild of the tail (`tail.replaceChildren()`
 *  in `refreshTail`) destroys every node including the ones the reader had
 *  open, since a fresh `<details>` always starts closed. A record arriving no
 *  longer causes one: `refreshTail` appends the new rows and leaves the rest
 *  standing, so an ordinary live session never reaches the rescue at all. What
 *  still does is a change that moves every row — a gap opening or closing, the
 *  session's state word changing under the trace — and those happen while a
 *  disclosure is open too. The caller is the one that carries `open` across
 *  it, keyed on the frame's own `seq` (stamped as `data-key` on the returned
 *  row) rather than on position, since this function only ever builds one row
 *  at a time and cannot see what came before it — and position shifts whenever
 *  the gap marker appears or closes.
 *
 *  Every row carries `data-line` regardless of kind, so a caller can find
 *  "the third thing in this trace" without caring whether it is a message, a
 *  tool call, or a footnote about a record that could not be sent whole.
 *
 *  `ctx` is only read by the approval card, which is the one row that is a
 *  control rather than a record: it needs to know whose session it is on,
 *  whether that session can still receive a decision, and what has already
 *  happened to this request. */
export function traceRow(item: TraceItem, ts: number, ctx: TraceContext): HTMLElement {
  switch (item.kind) {
    case 'nativePeerTurn': {
      // The parent answered this child. The child's own message sits above
      // the answer as a short quote, so the row reads as an exchange rather
      // than as a parent speaking out of nowhere; the receipt itself stays
      // behind a disclosure for anyone checking where the words came from.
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
      // What the tail folds consecutive links on: one child, named exactly.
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
        // Two links reading `Spawned` once sat in one conversation, one
        // opening the list and one opening a child. A link to a child is named
        // for that child; a link that can only reach the list says so.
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
      // The model's words are written as markdown and read better drawn from
      // it; the operator's own words, and a parent's task to a child, were not
      // written for display and stay exactly as typed. Formatting happens only
      // here, so every check that compares a record's text (a repeated
      // `result`, say) still compares the words as they arrived.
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
      // The flex row is a child of the summary rather than the summary itself —
      // see the stylesheet for what that costs when it is not.
      const row = el('div', { className: 'toolrow' });
      row.appendChild(triIcon());
      row.appendChild(el('span', { className: 'toolname' }, item.name));
      // toolSummary() always yields either the bare name or `${name}: value` —
      // the name goes in its own span for the accent colour, the rest follows
      // as plain text so the visible line still reads exactly as it did.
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
    // Reached only by a caller that skipped `drawnItems`, which decides what a
    // signal means; drawn as the unrecognised row it always was.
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
    // The session's own life: it stopped, it was picked up, it ended. Drawn
    // the way the gap marker is — a rule straight across the conversation with
    // a word on it — and deliberately not as a bubble of any kind. Nobody said
    // these. A note bubble (which is what the two older marks used to be) sits
    // in the column of things that were said and reads as one more remark; a
    // rule cuts the column in two, which is what actually happened to the
    // conversation, and is the one shape on this screen that already means
    // "the records either side of this are not continuous".
    //
    // Three things carry the meaning past the shape: the label, the time the
    // boundary itself happened (`item.at`, the registry's `state_since` — the
    // frame's own `ts` is only when the marker was written down, and a mark
    // owed by a one-shot process can be discharged a daemon restart later),
    // and the dot, which reuses the state pill's own vocabulary of filled for
    // live and a hollow ring for anything else.
    case 'lifecycle': {
      const row = el('div', { className: `lifemark is-${item.tone}` });
      row.setAttribute('data-line', '');
      // The subtype, unaltered: an agent reading this screen's DOM — or a test
      // asking which boundary this is — reads the word the server wrote rather
      // than parsing the prose beside it.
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
      // The server's own account of a transition nobody chose — a launch that
      // never connected, a handover nothing confirmed. It is the only
      // explanation the operator gets of those, and it is written in the
      // registry whether or not this screen shows it, so leaving it off would
      // be a screen that knows why and does not say.
      if (item.reason !== undefined) {
        const why = el('div', { className: 'lifemark-said' }, item.reason);
        why.setAttribute('data-lifecycle-reason', '');
        row.appendChild(why);
      }
      return row;
    }
    // The harness's own thread starting, drawn as the boundary a lifecycle
    // mark is — a rule with a word and a time on it — with no subtype claimed:
    // `data-lifecycle` names the control plane's words, and this is not one.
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
    // Something that was said somewhere this tunnel could not see it: the
    // operator carried the session on at a keyboard, and the control plane read
    // the words back out of the harness's own transcript afterwards. Drawn as
    // the row it would have been — an imported tool call is still a disclosure,
    // an imported reply is still a reply — with the claim about where it came
    // from added rather than a second way of drawing a message invented for it.
    //
    // Three things carry that claim: `data-imported`, which is what a test or
    // an agent reads; the words "from the terminal" on the label, which is what
    // a person reads; and the time, which comes from the transcript's own
    // record and never from the frame that carried it — the frame was written
    // at pick-up, which can be hours after the words were said.
    case 'imported': {
      const row = traceRow(item.item, item.at ?? ts, ctx);
      row.setAttribute('data-imported', '');
      row.classList.add('is-imported');
      const label = row.querySelector('.tlabel');
      if (label) label.append(' · from the terminal');
      // A turn the session was stopped in the middle of. The model's answer was
      // never written down anywhere, so this is not a reply still on its way —
      // it is a question that has no answer, and saying nothing would leave the
      // operator's own last words sitting at the bottom of the conversation
      // looking ignored. Deliberately the same shape as an undelivered chat,
      // which is the mark this screen already has for "said, and nothing came
      // back".
      if (item.unanswered) {
        const mark = el('div', { className: 'chat-fail' });
        mark.setAttribute('data-unanswered', '');
        mark.appendChild(crossIcon());
        mark.appendChild(el('span', {}, 'Never answered — the session was stopped'));
        row.appendChild(mark);
      }
      return row;
    }
    // The edge of a held period, reconstructed from the transcript's own
    // timestamps rather than witnessed. It reads as a lifecycle mark because
    // that is what it is to a reader — a rule across the conversation saying
    // the records either side are not continuous — but it deliberately does not
    // carry `data-lifecycle`: a query for "which boundaries did the control
    // plane record?" must not answer with one it inferred afterwards.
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
        // The server's own record, not what this device believes it sent:
        // another phone, an expiry, or the resident ending can settle a
        // request this screen is still showing as open. The outcome word
        // rather than the fact of one, because the card's sentence differs by
        // outcome and nothing below this point can go back and look it up.
        settled: ctx.settled.get(item.requestId) ?? null,
        ...(ctx.approvals?.get(item.requestId) ? { status: ctx.approvals.get(item.requestId)! } : {}),
        ...(ctx.chosen.get(item.requestId) ? { chosen: ctx.chosen.get(item.requestId)! } : {}),
        ...(ctx.typed?.get(item.requestId) ? { typed: ctx.typed.get(item.requestId)! } : {}),
      });
    case 'approvalResolved':
      return approvalResolvedRow(item, ts, ctx.offeredRule.has(item.requestId));
    // Something went wrong with the resident itself — its spool dropped work,
    // its harness would not start, it was asked something nothing could answer,
    // or it has no way to raise a card and will refuse for its whole life
    // rather than ask. Each of those is the only account the operator gets of
    // the thing it names, and each arrived here as a line of JSON until this
    // build.
    //
    // Drawn as a rule for the reason a lifecycle mark is: nobody said it, and a
    // bubble would put it in the column of things that were said. It carries
    // `data-failure` and deliberately not `data-lifecycle` — the same
    // separation `importedBoundary` keeps, and for the same reason: a query for
    // what the control plane recorded about a session's *life* must not be
    // answered with the shim's account of its own spool. Nothing about the
    // session's state changed here.
    //
    // No tone, because these records say nothing about whether the session is
    // up: the alarm register belongs to `lost`, the one mark that asks the
    // operator to go and look at the machine.
    case 'failure': {
      const row = el('div', { className: 'lifemark is-failure' });
      row.setAttribute('data-line', '');
      row.setAttribute('data-failure', item.subtype);
      const line = el('div', { className: 'lifemark-line' });
      line.appendChild(el('span', { className: 'rule' }));
      line.appendChild(el('span', { className: 'dot is-hollow' }));
      // These records carry no time of their own — the shim writes none — so
      // the frame's own stamp is the only clock there is.
      line.appendChild(el('span', { className: 'eyebrow' }, `${item.label} · ${clockTime(ts)}`));
      line.appendChild(el('span', { className: 'rule' }));
      row.appendChild(line);
      row.appendChild(el('div', { className: 'lifemark-said' }, item.detail));
      // The record's own account of this occurrence, where it carries one: the
      // binary that would not run, the errno, the request nothing understood.
      // The sentence above is the same on every occurrence by design, so this
      // is the whole of what tells one from another.
      if (item.reason !== undefined) {
        const why = el('div', { className: 'lifemark-said' }, item.reason);
        why.setAttribute('data-failure-reason', '');
        row.appendChild(why);
      }
      return row;
    }
  }
}

/** The words on a link that opens one child: `Open <name>`, falling back to
 *  the child's id where its row has not been seen — an identity either way,
 *  never a generic word two links could share. */
function childLinkLabel(childId: string, ctx: TraceContext): string {
  return `Open ${ctx.childNames?.get(childId) ?? childId}`;
}

/** What a row needs to know about the session it is being drawn in. The
 *  approval card reads most of it; the child links read `childNames`. */
export interface TraceContext {
  modelId: string;
  seq?: number;
  pathMessages?: PathMessageCache;
  h: Handlers;
  /** Display names of this session's immediate children, by id, so a typed
   *  link can be named for the child it opens. Absent where the caller has no
   *  activity map yet; the link then carries the id. */
  childNames?: ReadonlyMap<string, string>;
  /** The session's own state word, passed through rather than reduced to a
   *  boolean: the approval card decides both whether a decision can reach the
   *  harness and what to say where it cannot, and the two need different
   *  answers for `unreachable` than for a resident that ended. */
  stateWord: string;
  /** What the trace already records as the outcome of each request, by request
   *  id. A request absent from it has no outcome yet, and its card is still
   *  open. */
  settled: Map<string, ApprovalOutcome>;
  /** Request ids whose card offered the operator a rule to save — the harness's
   *  own "don't ask again".
   *
   *  Derived from the trace as a whole, like `settled`, because one record
   *  cannot answer it: an allow that carried no rule and an allow whose rule was
   *  dropped are the same bytes on the resolution, and only the *request* says
   *  whether there was ever a rule to save. Without it, "the rule was not saved"
   *  would appear under every plain Allow, including on the cards that offered
   *  nothing — and a line that is always there is not a signal. */
  offeredRule: Set<string>;
  /** What became of the decisions this device has sent, by request id. */
  approvals?: Map<string, ApprovalStatus>;
  /** Multi-select choices in progress, by request id, carried across a rebuild
   *  of the tail. */
  chosen: Map<string, Set<string>>;
  /** Words half-typed into a question's answer field, by request id and then
   *  by the question's position on the card — the same identity `chosen` is
   *  keyed on, and for the same reason: a card can ask more than one question
   *  and nothing about a question's words is unique across it.
   *
   *  Carried across a rebuild of the tail for the same reason as `chosen`, and
   *  with more to lose: a choice can be re-tapped from what is on the screen,
   *  where a pasted token cannot be retyped from anything.
   *
   *  Optional where `chosen` is required, so a caller drawing one row on its
   *  own need not supply it; both paths in `refreshTail` pass it explicitly. */
  typed?: Map<string, Map<number, string>>;
  /** How this phone draws a conversation: the model's bubbles read here. */
  display: DisplayPrefs;
}

/** The mark for a chat that could not be delivered: the bubble the resident
 *  never got to echo back. Built to read like an ordinary outgoing bubble —
 *  same role, same alignment — with the one addition that says why it does
 *  not belong among the rest: not delivered must not look delivered, and
 *  silence here would look exactly like a model that is simply thinking. The
 *  operator's own copy of the text — the one they can still act on — is
 *  restored to the composer by `restoreUndeliveredDraft`, not left sitting
 *  only in this bubble. A send whose receipt never came (`status.unknown`)
 *  draws only a grey line instead, below. Used by `refreshTail`
 *  (`session-tail.ts`), where the tail's redraw decision lives. */
/** How many characters of a sent message the "Delivery unknown" line quotes
 *  before it cuts the rest to `…`: enough to recognise the message, short
 *  enough to stay one line on a phone. */
export const UNKNOWN_QUOTE_CHARS = 40;

/** A sent message's words as one line: runs of whitespace become one space,
 *  and anything past `UNKNOWN_QUOTE_CHARS` characters becomes `…`. */
export function quotedWords(text: string): string {
  const words = text.replace(/\s+/g, ' ').trim();
  const chars = Array.from(words);
  return chars.length > UNKNOWN_QUOTE_CHARS ? `${chars.slice(0, UNKNOWN_QUOTE_CHARS).join('').trimEnd()}…` : words;
}

export function chatFailureRow(status: ChatStatus): HTMLElement {
  // No receipt by the deadline: the message may well have arrived, so this is
  // not a failure and must not look like one. One small grey line under the
  // conversation, with no copy of the bubble and no red: a second copy of the
  // words reads as a second message, and red reads as "not sent".
  if (status.unknown) {
    const row = el('div', { className: 'chat-unknown' });
    row.setAttribute('data-line', '');
    row.setAttribute('data-chat-status', 'unknown');
    // Named by its words, so the line reads the same whether or not the
    // message arrived: there is no bubble beside it to say which send it was.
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

/** Whether the session is a live chat or settled history to return to.
 *
 *  A mode, not a screen: the two were separate views keyed on separate shell
 *  attributes, so the routing between them found no shell it recognised and
 *  rebuilt from scratch at exactly the moment a stop or a resume landed.
 *
 *  Three words, not the six the server can send: this is what the composer,
 *  the trace divider and the placeholder need to know, and `unreachable` is
 *  its own value because a resident whose death is unproven is not settled
 *  history the way `stopped` and `handed-off` are. Which control the action
 *  slot offers is decided from the row's own state word, not from this —
 *  see `stateWord` below. */
export type SessionMode = 'running' | 'stopped' | 'unreachable';

export interface SessionState {
  mode: SessionMode;
  /** The drawn-message cache, held by app.ts. Views note draws; the model
   *  records the requests and app.ts sends them. */
  pathMessages?: PathMessageCache;
  bulkRemoval?: BulkRemovalState;
  bulkConnected?: boolean;
  /** Full latest projection, used only to keep parent rows disabled while a
   *  descendant remains extant. */
  allModels?: readonly ActivityRow[];
  pane?: 'conversation' | 'spawned';
  /** The screen's name where it is not a resident's folder: the unidentified
   *  row, which has none. */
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
    /** Whether the owner's unidentified channel holds anything, which draws
     *  the "Unidentified sub-agent" row. */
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
  /** Where Back returns in app navigation. */
  backTarget?: 'workspaces' | 'spawned' | 'conversation';
  /** The row's own state word, exactly as the server sent it — one of the
   *  six lifecycle states, or a word this build does not recognise. The
   *  action slot decides Stop vs Pick up from this rather than from `mode`,
   *  which collapses `starting`, `handing-off` and `unreachable` into one
   *  value and cannot tell `stopped` from `handed-off` at all. */
  stateWord: string;
  /** Whether the server says a kill is in flight for this resident — the
   *  activity row's own `stopping`, which the list already draws its pill
   *  from. Carried here so the header and the row cannot disagree: the flag
   *  is derived per publish and sits *over* any of the six state words, so a
   *  header reading `stateWord` alone says `Running` for the whole length of
   *  a stop while the row beside it says `Stopping…`.
   *
   *  Optional because absent means *no row to read it from* — the same shape
   *  `dir`, `harness` and `row` have, and true of a freshly launched resident
   *  whose activity map has not caught up. `statePill` already defaults the
   *  flag to false, so an absent one draws exactly what this screen drew
   *  before it existed. */
  stopping?: boolean;
  frames: Frame[];
  /** Latest durable coordinator projection, keyed by its stable message id.
   *  The tail uses its folded delivery stage so an older replayed trace frame
   *  cannot move a message backwards from harness acceptance to transport
   *  acceptance. */
  coordinatorMessages?: ReadonlyMap<string, CoordinatorProjection>;
  gap: { count: number } | null;
  stop: StopStatus | null;
  resume: ResumeStatus | null;
  /** The most recent chat this device sent, if the control plane answered
   *  that it could not be delivered. `null` once a chat lands, or before this
   *  device has sent one at all. */
  chat: ChatStatus | null;
  /** What became of each approval decision this device has sent on this
   *  session, by request id. Absent where it has sent none — which is every
   *  session until the first tap on a card. */
  approvals?: Map<string, ApprovalStatus>;
  /** A half-typed message to start the composer with. Only read where the
   *  composer is built fresh — opening a different model — since a mode flip
   *  no longer rebuilds it. */
  draft?: string;
  /** Only meaningful when mode === 'stopped'; the row's own last_activity. */
  stoppedAt?: number;
  /** The resident's working directory, from the activity-map row. Shown once
   *  in the header rather than in the conversation, where the harness's own
   *  per-turn init record used to put it. */
  dir?: string;
  /** A normalized composition decision for the conversation-header single
   *  forget action. Views do not infer ancestry or lifecycle eligibility. */
  canRemove?: boolean;
  /** The same removal slice used by the workspace/list confirmation, so the
   *  single-forget outcome, pending nonce, and disarm rules stay shared. */
  removal?: ListView;
  /** Which harness this resident runs, from its own activity-map row.
   *
   *  The trace mapper cannot read this off a record: `type` names a Claude
   *  record kind and, one level down, a Codex thread item, so the two
   *  vocabularies overlap and a record alone cannot say which it is. It is
   *  carried here rather than looked up at the row, because the tail maps
   *  every frame it draws and the answer is a property of the session.
   *
   *  Optional, and read as `'claude-code'` where absent, matching the wire —
   *  which omits the field for the default. A session opened before its
   *  activity-map row has arrived has no row to read it from, and the
   *  overwhelmingly common resident is a Claude one.
   */
  harness?: Harness;
  /** The model this resident reported running, from the one source both the
   *  banner and the eyebrow read — `reportedHarnessModel` in
   *  `model/harness-model.ts`, which is the activity row's own field falling
   *  back to what a Claude `init` record said on the way past.
   *
   *  Composed by the caller rather than resolved here, so the fallback cannot
   *  be applied on one screen and forgotten on another: the two sources have
   *  different latencies, and reading the title from one and the arrow from the
   *  other puts an arrow-cleared-but-old-model frame on the operator's screen.
   *
   *  Absent means *not reported*, which a session says in a sentence rather
   *  than a blank. */
  harnessModel?: string;
  /** Who serves this session's model, where it is not the harness's own
   *  vendor. The banner names it beside the model. */
  provider?: Provider;
  /** The model a switch is waiting on, where one is still owed — the whole of
   *  the pending state, drawn as an arrow in the line under the bar.
   *
   *  Decided by `pendingHarnessModel` (`model/harness-model.ts`) rather than
   *  here, because the rule is change detection against what was reported at
   *  the moment of the tap and not equality against what was asked for. */
  switchingTo?: string;
  /** Whether the model sheet is open over this conversation, and what became
   *  of the last switch asked for from it. */
  modelPickerOpen?: boolean;
  harnessModelSwitch?: HarnessModelSwitch;
  /** This session's own activity-map row, for the four context fields the
   *  gauge and its sheet read. Absent until the map has mentioned the
   *  resident, which is exactly when the gauge shows a dash for want of a
   *  reading — the same drawing, for a cause the sheet names. */
  row?: ModelRow;
  /** Whether the compact sheet is open over this conversation, and what became
   *  of the last compact asked for from it. */
  compactOpen?: boolean;
  compact?: CompactStatus;
  /** How this phone draws a conversation, kept on the phone. Absent reads as
   *  the defaults, which is what a phone that never chose anything has. */
  display?: DisplayPrefs;
}

/** A grant row's reason. The sandbox sentence is an instruction to the
 *  operator, so it reads in the row's own text style; every other reason is
 *  evidence from the server and keeps the quieter monospace. */
function grantReason(text: string): HTMLElement {
  const className = text === SANDBOX_UNAVAILABLE_SENTENCE ? 'grant-status-copy' : 'grant-status-reason';
  const reason = el('div', { className }, text);
  reason.setAttribute('data-grant-reason', '');
  return reason;
}

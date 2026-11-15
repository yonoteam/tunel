/**
 * The confirmation behind the context gauge.
 *
 * The same bottom sheet Remove already uses. This app has exactly one
 * confirmation idiom and a second one would be its own defect — so the shape,
 * the scrim, the dismiss-on-backdrop and the two-button row are all the
 * removal sheet's, and only the words differ.
 *
 * The paragraph about files is the load-bearing one and is a deliberate echo of
 * the removal sheet's "The files are untouched". The fear a person has here is
 * that they are about to lose their work, and the answer to a fear is a
 * sentence, not a tooltip.
 */
import { dismissible, el } from './parts.js';
import { noNumberReason } from './gauge.js';
import type { CompactStatus } from '../model/types.js';
import type { ModelRow } from './types.js';

/** Roughly, and in the operator's own units. The exact figure is on the gauge;
 *  what the sentence is for is scale. */
function thousands(n: number): string {
  return n.toLocaleString('en-US');
}

/** What the sheet says about a session with no number to show.
 *
 *  Two causes, two sentences. The wire keeps them separable precisely so this
 *  can tell them apart: explaining a harness that never reported its window
 *  with the stale-shim sentence would send the operator to stop and restart a
 *  session that would behave identically afterwards. */
function unknownSentence(row: ModelRow | undefined): string {
  return noNumberReason(row) === 'no-window'
    ? 'No percentage — the harness didn’t say how large its context is.'
    : 'Unknown. Restart the session to see it.';
}

/** The outcome line, in the operator's words rather than the server's.
 *
 *  Every word the server can answer with gets a sentence of its own, the same
 *  discipline the removal outcomes follow. `busy` in particular is not a
 *  failure and must not read as one: nothing was attempted and asking again in
 *  a moment works. */
export function compactStatusText(s: CompactStatus): string {
  if (s.state === 'pending') return 'Compacting… this can take a minute.';
  if (s.state === 'unacknowledged') {
    return 'No answer — it may not have compacted.';
  }
  switch (s.result) {
    case 'compacted':
      return 'Compacted. The conversation continues from a summary.';
    case 'busy':
      return 'Busy mid-turn — try again in a moment.';
    case 'unanswered':
      return 'The session didn’t answer. Restart it, then try again.';
    case 'refused':
    case 'failed':
      // The harness's own sentence where there is one. It says more than any
      // word this app would put in its place — a refused compaction on Claude
      // answers "Not enough messages to compact.", which is actionable in a
      // way "failed" is not.
      return s.detail ?? 'Compacting failed.';
    default:
      return `Failed (${s.result ?? 'unknown'}).`;
  }
}

/** Which tone the outcome reads as. `busy` is informational: nothing went
 *  wrong and nothing was lost, and there is something to try again. */
export function compactStatusClass(s: CompactStatus): string {
  if (s.state === 'pending') return 'is-pending';
  if (s.state === 'unacknowledged') return 'is-halt';
  if (s.result === 'compacted') return 'is-ok';
  if (s.result === 'busy') return 'is-pending';
  return 'is-halt';
}

export interface CompactSheetView {
  readonly modelId: string;
  readonly row?: ModelRow;
  readonly status?: CompactStatus;
  /** Context may be readable while compaction is not measured for this
   *  execution route. Independent sessions retain the historical default. */
  readonly canCompact?: boolean;
}

export interface CompactSheetHandlers {
  onCompact?(modelId: string): void;
  onCloseCompact(): void;
}

export function renderCompactSheet(v: CompactSheetView, h: CompactSheetHandlers): HTMLElement {
  const { row, status } = v;
  const pct = row?.context_pct;

  const wrap = el('div', { className: 'sheetwrap' });
  wrap.setAttribute('data-compact-wrap', '');
  // Only a tap on the dimmed area itself, never one that started inside the
  // sheet and bubbled out of it.
  wrap.addEventListener('click', (ev) => { if (ev.target === wrap) h.onCloseCompact(); });

  const sheet = el('div', { className: 'sheet' });
  sheet.setAttribute('data-compact-sheet', v.modelId);
  sheet.setAttribute('role', 'dialog');
  sheet.setAttribute('aria-modal', 'true');

  sheet.appendChild(el('h3', {}, pct !== undefined ? `Context: ${pct}% used` : 'Context'));

  if (pct !== undefined && row?.context_used !== undefined && row?.context_window !== undefined) {
    sheet.appendChild(el('p', { className: 'hint' },
      `About ${thousands(row.context_used)} of ${thousands(row.context_window)} tokens are in use in this conversation.`));
  } else {
    const line = el('p', { className: 'hint' }, unknownSentence(row));
    line.setAttribute('data-context-unknown-why', noNumberReason(row) ?? 'not-reported');
    sheet.appendChild(line);
  }

  const canCompact = v.canCompact ?? true;
  if (canCompact) {
    sheet.appendChild(el('p', {},
      'Compacting asks the model to write a summary of the conversation so far and carry on from that summary. Detail is lost.'));
    sheet.appendChild(el('p', {},
      'Your files are untouched, and this transcript stays exactly as it is.'));
  } else {
    const unavailable = el('p', { className: 'hint' },
      'Context usage is available, but no measured compaction action is available for this native task.');
    unavailable.setAttribute('data-compaction-unavailable', '');
    sheet.appendChild(unavailable);
  }

  // Only where the harness reports one. Codex says how full it is and not what
  // it does about it, so a Codex sheet omits this rather than inventing a
  // number the code does not have.
  if (row?.context_threshold_pct !== undefined) {
    const t = el('p', { className: 'hint' },
      `This session compacts itself at about ${row.context_threshold_pct}%, so there is no hurry.`);
    t.setAttribute('data-context-threshold', String(row.context_threshold_pct));
    sheet.appendChild(t);
  }

  if (status) {
    const line = el('div', { className: `statusbanner ${compactStatusClass(status)}` });
    line.setAttribute('data-compact-status', status.state);
    if (status.result !== undefined) line.setAttribute('data-compact-result', status.result);
    line.setAttribute('role', 'status');
    line.appendChild(el('div', { className: 's-main' }, compactStatusText(status)));
    // Only a red line can be put away, and only this compact: the next tap
    // signs a new nonce and its outcome shows again.
    const red = compactStatusClass(status) === 'is-halt';
    const key = `compact:${v.modelId}:${status.nonce ?? `${status.state}:${status.result ?? ''}`}`;
    if (!red || dismissible(line, key)) sheet.appendChild(line);
  }

  const no = el('button', { className: 'btn btn--wide' }, 'Not now') as HTMLButtonElement;
  no.setAttribute('data-compact-no', '');
  no.addEventListener('click', () => h.onCloseCompact());
  // Accent and deliberately not the halt red that Remove wears. Compacting
  // costs the model's memory of the detail; it deletes nothing on the server,
  // and dressing it as a destructive act would make the two look alike.
  sheet.appendChild(no);
  if (canCompact && h.onCompact) {
    const yes = el('button', { className: 'btn btn--wide btn--accent' }, 'Compact') as HTMLButtonElement;
    yes.setAttribute('data-compact-yes', '');
    // Held only while one is actually in flight. A second tap would send a second
    // signed compact for a conversation the first may already have summarised.
    yes.disabled = status?.state === 'pending';
    yes.addEventListener('click', () => h.onCompact!(v.modelId));
    sheet.appendChild(yes);
  }

  wrap.appendChild(sheet);
  return wrap;
}

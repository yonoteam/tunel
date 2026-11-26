/**
 * Match the removal confirmation's sheet, scrim, backdrop dismissal and button
 * row so confirmations remain consistent. State visibly that files are
 * untouched, as in the removal sheet, to address concern about losing work.
 */
import { dismissible, el } from './parts.js';
import { noNumberReason } from './gauge.js';
import type { CompactStatus } from '../model/types.js';
import type { ModelRow } from './types.js';

function thousands(n: number): string {
  return n.toLocaleString('en-US');
}

/** Distinguish missing usage from a missing context window. Restarting cannot
 *  fix a harness that reports usage without a window size. */
function unknownSentence(row: ModelRow | undefined): string {
  return noNumberReason(row) === 'no-window'
    ? 'No percentage — the harness didn’t say how large its context is.'
    : 'Unknown. Restart the session to see it.';
}

/** The status text gives each outcome its own sentence. In particular, `busy` means nothing
 *  was attempted and retrying after the turn can succeed. */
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
      // Preserve actionable harness detail, such as Claude's
      // "Not enough messages to compact.", instead of a generic failure.
      return s.detail ?? 'Compacting failed.';
    default:
      return `Failed (${s.result ?? 'unknown'}).`;
  }
}

/** The status class treats `busy` as informational: nothing was lost and the operator can retry. */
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
  /** A route can report context usage without a measured compaction action.
   *  Omission enables compaction for independent sessions. */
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
  // A click bubbling from inside the sheet must not dismiss it.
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

  // Codex reports usage without an automatic compaction threshold. Do not
  // infer a threshold from usage alone.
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
    // Key dismissal by nonce so a new compact request shows its outcome again.
    const red = compactStatusClass(status) === 'is-halt';
    const key = `compact:${v.modelId}:${status.nonce ?? `${status.state}:${status.result ?? ''}`}`;
    if (!red || dismissible(line, key)) sheet.appendChild(line);
  }

  const no = el('button', { className: 'btn btn--wide' }, 'Not now') as HTMLButtonElement;
  no.setAttribute('data-compact-no', '');
  no.addEventListener('click', () => h.onCloseCompact());
  sheet.appendChild(no);
  if (canCompact && h.onCompact) {
    // Use the accent color to distinguish compaction, which loses context detail
    // but deletes no server files, from destructive removal.
    const yes = el('button', { className: 'btn btn--wide btn--accent' }, 'Compact') as HTMLButtonElement;
    yes.setAttribute('data-compact-yes', '');
    // Prevent a second request from compacting an already summarised conversation.
    yes.disabled = status?.state === 'pending';
    yes.addEventListener('click', () => h.onCompact!(v.modelId));
    sheet.appendChild(yes);
  }

  wrap.appendChild(sheet);
  return wrap;
}

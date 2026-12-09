/**
 * Match the removal confirmation's sheet, scrim, backdrop dismissal and button
 * row so confirmations remain consistent. What compacting does, and that
 * files and the transcript remain, is behind the sheet's ?: the operator
 * knows what compacting is.
 */
import { dismissible, el, helpButton, helpRow, sheetWrap, withToneIcon } from './parts.js';
import { compactSheetLine, COMPACT_SHEET_SENTENCE } from '../model/server-words.js';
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
    ? 'Context size unknown.'
    : COMPACT_SHEET_SENTENCE.unknown;
}

/** The status text gives each outcome its own sentence. In particular, `busy` means nothing
 *  was attempted and retrying after the turn can succeed. */
export function compactStatusText(s: CompactStatus): string {
  if (s.state === 'pending') return COMPACT_SHEET_SENTENCE.compacting;
  if (s.state === 'unacknowledged') return compactSheetLine('unanswered', '').line;
  return compactSheetLine(s.result ?? '', s.detail ?? '').line;
}

/** The status class treats `busy` as informational: nothing was lost and the operator can retry. */
export function compactStatusClass(s: CompactStatus): string {
  if (s.state === 'pending') return 'is-pending';
  if (s.state === 'unacknowledged') return 'is-halt';
  if (s.result === 'compacted') return 'is-ok';
  if (s.result === 'busy') return 'is-pending';
  return 'is-halt';
}

/** A request awaiting its answer, also past the server's deadline, while the
 *  resident runs. A resident that stopped is compacting nothing, and a request
 *  it never answered must not hold the button. */
export function isCompacting(status: CompactStatus | undefined, row: ModelRow | undefined): boolean {
  return status?.state === 'pending' && (row === undefined || row.state === 'running');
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

  const wrap = sheetWrap('data-compact-wrap', () => h.onCloseCompact());

  const sheet = el('div', { className: 'sheet' });
  sheet.setAttribute('data-compact-sheet', v.modelId);
  sheet.setAttribute('role', 'dialog');
  sheet.setAttribute('aria-modal', 'true');

  const help = helpButton({
    about: 'Context',
    text: 'Compacting replaces the conversation with a summary. Files and this transcript remain.',
  });
  sheet.append(helpRow(el('h3', {}, pct !== undefined ? `Context: ${pct}% used` : 'Context'), help), help.text);

  if (pct !== undefined && row?.context_used !== undefined && row?.context_window !== undefined) {
    sheet.appendChild(el('p', { className: 'hint' },
      `About ${thousands(row.context_used)} of ${thousands(row.context_window)} tokens are in use in this conversation.`));
  } else {
    const line = el('p', { className: 'hint' }, unknownSentence(row));
    line.setAttribute('data-context-unknown-why', noNumberReason(row) ?? 'not-reported');
    sheet.appendChild(line);
  }

  const canCompact = v.canCompact ?? true;
  if (!canCompact) {
    const unavailable = el('p', { className: 'hint' },
      COMPACT_SHEET_SENTENCE.unsupported);
    unavailable.setAttribute('data-compaction-unavailable', '');
    sheet.appendChild(unavailable);
  }

  // Codex reports usage without an automatic compaction threshold. Do not
  // infer a threshold from usage alone.
  if (row?.context_threshold_pct !== undefined) {
    const t = el('p', { className: 'hint' },
      `Compacts itself at about ${row.context_threshold_pct}%.`);
    t.setAttribute('data-context-threshold', String(row.context_threshold_pct));
    sheet.appendChild(t);
  }

  const compacting = isCompacting(status, row);
  // While compacting, the button itself says so and no line is drawn.
  if (status && status.state !== 'pending') {
    const line = el('div', { className: `statusbanner ${compactStatusClass(status)}` });
    withToneIcon(line);
    line.setAttribute('data-compact-status', status.state);
    if (status.result !== undefined) line.setAttribute('data-compact-result', status.result);
    line.setAttribute('role', 'status');
    line.appendChild(el('div', { className: 's-main' }, compactStatusText(status)));
    // Key dismissal by nonce so a new compact request shows its outcome again.
    const red = compactStatusClass(status) === 'is-halt';
    const key = `compact:${v.modelId}:${status.nonce ?? `${status.state}:${status.result ?? ''}`}`;
    if (!red || dismissible(line, key)) sheet.appendChild(line);
  }

  const no = el('button', { className: 'btn btn--wide' }, 'Cancel') as HTMLButtonElement;
  no.setAttribute('data-compact-no', '');
  no.addEventListener('click', () => h.onCloseCompact());
  sheet.appendChild(no);
  if (canCompact && h.onCompact) {
    // Use the accent color to distinguish compaction, which loses context detail
    // but deletes no server files, from destructive removal.
    const yes = el('button', { className: 'btn btn--wide btn--accent' },
      compacting ? COMPACT_SHEET_SENTENCE.compacting : 'Compact') as HTMLButtonElement;
    yes.setAttribute('data-compact-yes', '');
    // Prevent a second request from compacting an already summarised conversation.
    yes.disabled = compacting;
    yes.addEventListener('click', () => h.onCompact!(v.modelId));
    sheet.appendChild(yes);
  }

  wrap.appendChild(sheet);
  return wrap;
}

import type { BulkRemovalScope, BulkRemovalState } from '../model/bulk-removal.js';
import {
  isBulkRemovalEligible, isBulkRemovalResultIneligible, sameBulkRemovalScope,
} from '../model/bulk-removal.js';
import type { ActivityRow } from '../model/types.js';
import { el } from './parts.js';
import { spawnedName } from './status-dot.js';
import type { Handlers } from './types.js';

const matchesScope = sameBulkRemovalScope;

function button(
  label: string, marker: string, handler: (() => void) | undefined, className = 'btn btn--sm',
): HTMLButtonElement {
  const result = el('button', { className }, label) as HTMLButtonElement;
  result.setAttribute(marker, '');
  result.style.minHeight = '44px';
  if (handler) result.addEventListener('click', handler);
  else result.disabled = true;
  return result;
}

function plural(count: number, singular: string, pluralWord = `${singular}s`): string {
  return count === 1 ? singular : pluralWord;
}

/** The status text uses the landing's outcome text on both screens. Full success removes the
 *  rows without a message. */
function statusText(state: BulkRemovalState, rows: readonly ActivityRow[]): string | undefined {
  if (state.request?.state === 'pending') return 'Removing…';
  return bulkOutcomeText(state, rows);
}

/** The selected ids represent selected boxes rather than every descendant they include. A landing
 *  box selects a whole tree. In the Spawned pane each box selects a direct child. */
export function tickedIds(ids: Iterable<string>, rows: readonly ActivityRow[]): string[] {
  const set = new Set(ids);
  return [...set].filter((id) => {
    const parent = rows.find((row) => row.id === id)?.parent_id;
    return parent === undefined || !set.has(parent);
  });
}

/** The caller renders the reason text. The checkbox references its id. */
export function blockedReasonId(id: string): string {
  return `bulk-reason-${id}`;
}

/** Refusal phrases follow the resident's name. Unlisted reasons display verbatim. */
const REFUSED_PHRASE: Record<string, string> = {
  running: 'is running',
  starting: 'is starting',
  'handing-off': 'is being handed over',
  reconfiguring: 'is reconfiguring',
  discovered: 'is still active',
  cancelling: 'is still active',
  attached: 'still has a process attached',
  'in-use': 'is open in a terminal',
  'maybe-in-use': 'may be open in a terminal',
  unreachable: 'may still be running',
  busy: 'was not tried (busy)',
  failed: 'couldn’t be removed',
  'has-children': 'has sub-agents',
  stale: 'changed since it was selected',
  unknown: 'has an unknown status',
};

/** Full success removes rows without a message. Treat `not-found` as success
 *  because the row is already absent. */
export function bulkOutcomeText(
  state: BulkRemovalState, rows: readonly ActivityRow[],
): string | undefined {
  const request = state.request;
  if (!request || request.state === 'pending') return undefined;
  if (request.state === 'unacknowledged') return 'No answer. Check the list.';
  const name = (id: string) => rows.find((row) => row.id === id)?.name ?? id;
  // Report only selected roots. Their sub-agents share the removal outcome
  // and are not listed separately on the landing.
  const roots = tickedIds(request.modelIds, rows);
  const refused = roots.filter((id) => {
    const result = state.outcomes.get(id);
    return result !== undefined && result !== 'forgotten' && result !== 'not-found';
  });
  const unreturned = roots.filter((id) => !state.outcomes.has(id));
  if (refused.length + unreturned.length === 0) return undefined;
  const removed = roots.some((id) => state.outcomes.get(id) === 'forgotten');
  if (!removed && unreturned.length === 0 && refused.every((id) => state.outcomes.get(id) === 'busy')) {
    return 'Busy — nothing removed. Try again.';
  }
  const clauses = [
    ...refused.map((id) => {
      const result = state.outcomes.get(id)!;
      return `${name(id)} ${REFUSED_PHRASE[result] ?? `failed (${result})`}`;
    }),
    ...unreturned.map((id) => `${name(id)} got no answer`),
  ];
  return `${clauses.length} not removed: ${clauses.join('; ')}.`;
}

/** Supply visible rows separately from the full activity projection:
 *  direct-child eligibility needs descendants, but Select all must include
 *  only rows on the current screen. */
export function renderBulkRemovalControls(
  scope: BulkRemovalScope,
  visibleRows: readonly ActivityRow[],
  allRows: readonly ActivityRow[],
  state: BulkRemovalState | undefined,
  handlers: Handlers,
  canCommit = true,
): HTMLElement {
  const controls = el('div', { className: 'bulk-removal-controls' });
  const active = state?.active === true && matchesScope(state.scope, scope);
  if (!active || !state) {
    controls.appendChild(button('Edit', 'data-edit-residents', () => handlers.onBulkEdit?.(scope)));
    return controls;
  }

  const eligibleVisible = visibleRows.filter((row) => isBulkRemovalEligible(row, scope, allRows)
    && !isBulkRemovalResultIneligible(state.outcomes.get(row.id), state.request?.state));
  if (state.confirming) {
    const panel = el('section', { className: 'bulk-confirmation' });
    panel.setAttribute('data-bulk-confirmation', '');
    panel.setAttribute('role', 'group');
    const count = tickedIds(state.selected, allRows).length;
    panel.appendChild(el('p', {}, `Remove ${count} ${plural(count, 'resident')}?`));
    if ((state.finishedCount ?? 0) > 0) {
      const line = el('p', {}, `This also removes ${state.finishedCount} finished sub-agents.`);
      line.setAttribute('data-finished-removal-count', '');
      panel.appendChild(line);
    }
    panel.appendChild(button('Cancel', 'data-bulk-cancel', () => handlers.onBulkCancel?.()));
    const commit = button(`Remove ${count} ${plural(count, 'resident')}`, 'data-bulk-confirm-send',
      () => handlers.onBulkSend?.(), 'btn btn--sm btn--danger');
    commit.disabled = state.selected.size === 0 || !canCommit || state.request?.state === 'pending';
    panel.appendChild(commit);
    controls.appendChild(panel);
    return controls;
  }

  const toolbar = el('div', { className: 'bulk-removal-toolbar' });
  const done = button('Done', 'data-bulk-done', () => handlers.onBulkExit?.());
  toolbar.appendChild(done);
  const selectAll = button('Select all', 'data-select-all', () => handlers.onBulkSelectAll?.());
  selectAll.disabled = eligibleVisible.length === 0 || state.request?.state === 'pending';
  toolbar.appendChild(selectAll);
  // Put the count on Remove to keep the toolbar on one phone row. With no
  // selection, show Cancel: a disabled Remove (0) obscured how to exit.
  // Change that control to Remove once at least one resident is selected.
  if (state.selected.size === 0) {
    const cancel = button('Cancel', 'data-forget-many', () => handlers.onBulkExit?.());
    cancel.setAttribute('data-bulk-exit', '');
    toolbar.appendChild(cancel);
  } else {
    const remove = button(`Remove (${tickedIds(state.selected, allRows).length})`, 'data-forget-many',
      () => handlers.onBulkConfirm?.(), 'btn btn--sm btn--danger');
    remove.disabled = !canCommit || state.request?.state === 'pending';
    toolbar.appendChild(remove);
  }
  controls.appendChild(toolbar);

  const outcome = statusText(state, allRows);
  if (outcome) {
    const status = el('p', { className: 'bulk-removal-status' }, outcome);
    status.setAttribute('role', 'status');
    status.setAttribute('data-bulk-status', '');
    controls.appendChild(status);
  }
  return controls;
}

/** Explain subtree restrictions or descendants removed only with their root. */
export interface SelectionControlOptions {
  /** Descendants in a root's nested tree cannot be selected independently. */
  readonly withRoot?: string;
  /** The caller renders this reason visibly under `blockedReasonId(row.id)`. */
  readonly blockedBy?: string;
}

/** The selection control uses a native checkbox for touch, pointer, keyboard and screen-reader input.
 *  The transparent input covers the 44px label. Its square supplies the visible
 *  box that can be ticked, without visible text or a separate text button. */
export function renderBulkSelectionControl(
  row: ActivityRow,
  scope: BulkRemovalScope,
  allRows: readonly ActivityRow[],
  state: BulkRemovalState,
  handlers: Handlers,
  options: SelectionControlOptions = {},
): HTMLLabelElement {
  const selected = state.selected.has(row.id);
  const label = el('label', { className: 'bulk-row-select' }) as HTMLLabelElement;
  label.setAttribute('data-bulk-select-for', row.id);
  const input = el('input') as HTMLInputElement;
  input.type = 'checkbox';
  input.setAttribute('data-bulk-select', row.id);
  input.setAttribute('aria-label', spawnedName(row));
  input.checked = selected;
  const blocked = options.blockedBy
    ?? (options.withRoot !== undefined ? `Removed together with ${options.withRoot}` : undefined);
  input.disabled = options.withRoot !== undefined
    || blocked !== undefined
    || !isBulkRemovalEligible(row, scope, allRows)
    || isBulkRemovalResultIneligible(state.outcomes.get(row.id), state.request?.state)
    || state.request?.state === 'pending';
  if (options.blockedBy !== undefined) {
    input.setAttribute('aria-describedby', blockedReasonId(row.id));
    label.title = options.blockedBy;
  } else if (blocked !== undefined) {
    const reason = el('span', { className: 'vh' }, blocked);
    reason.id = blockedReasonId(row.id);
    reason.setAttribute('data-bulk-blocked-reason', row.id);
    input.setAttribute('aria-describedby', reason.id);
    label.title = blocked;
    label.appendChild(reason);
  }
  // Touch, pointer and space-bar input produce `click`, including on detached
  // nodes where `change` does not fire. Restore the model's checked state so
  // a rejected toggle does not leave the checkbox changed.
  input.addEventListener('click', () => {
    input.checked = selected;
    handlers.onBulkToggle?.(row.id);
  });
  const box = el('span', { className: 'bulk-row-box' });
  box.setAttribute('aria-hidden', 'true');
  label.append(input, box);
  return label;
}

/** Restore checkbox focus by resident id after replacing selection controls. */
export function captureBulkSelectionFocus(container: HTMLElement): () => void {
  const active = container.ownerDocument.activeElement;
  // Avoid the global constructor: the element may belong to another realm,
  // or a test worker may already have released its DOM global.
  const id = active !== null && container.contains(active)
    ? active.getAttribute('data-bulk-select') : null;
  return () => {
    if (id === null) return;
    for (const control of container.querySelectorAll<HTMLElement>('[data-bulk-select]')) {
      if (control.getAttribute('data-bulk-select') === id) {
        control.focus();
        return;
      }
    }
  };
}

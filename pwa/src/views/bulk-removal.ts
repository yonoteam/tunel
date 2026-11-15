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

/** The line under an open selection. While the ask is in flight it says so;
 *  once it settles it is the landing's own line, so full success says
 *  nothing — the rows simply leave — and a refusal or a silence reads the
 *  same on both screens. */
function statusText(state: BulkRemovalState, rows: readonly ActivityRow[]): string | undefined {
  if (state.request?.state === 'pending') return 'Removing…';
  return bulkOutcomeText(state, rows);
}

/** The ids among `ids` the operator ticked: those whose row has no parent,
 *  or whose parent is not itself among them. A landing tick takes a root's
 *  whole tree into the selection, and the operator counts the one box, not
 *  the tree; in the Spawned pane this is each ticked direct child. */
export function tickedIds(ids: Iterable<string>, rows: readonly ActivityRow[]): string[] {
  const set = new Set(ids);
  return [...set].filter((id) => {
    const parent = rows.find((row) => row.id === id)?.parent_id;
    return parent === undefined || !set.has(parent);
  });
}

/** The id of the visible sentence saying why a row's box is disabled. The
 *  caller draws it; the box only points at it. */
export function blockedReasonId(id: string): string {
  return `bulk-reason-${id}`;
}

/** What a refused removal reads as after a name: short, in the operator's
 *  words. A word with no entry here is still shown, as itself. */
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

/** The one line the landing shows once a removal has settled and the
 *  selection is gone, or `undefined` when there is nothing to report. Full
 *  success says nothing — the rows simply leave — and so does a request still
 *  in flight. `not-found` is not a refusal here: the row is gone either way. */
export function bulkOutcomeText(
  state: BulkRemovalState, rows: readonly ActivityRow[],
): string | undefined {
  const request = state.request;
  if (!request || request.state === 'pending') return undefined;
  if (request.state === 'unacknowledged') return 'No answer. Check the list.';
  const name = (id: string) => rows.find((row) => row.id === id)?.name ?? id;
  // One line per ticked resident: its sub-agents went with it or stayed with
  // it, and the landing no longer lists them, so they are not named.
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

/** A surface-keyed selection toolbar and one plural confirmation. The caller
 *  supplies only visible rows separately from the full activity projection:
 *  direct-child eligibility needs descendants, while Select all must never
 *  reach a row outside the current surface. */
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
  // The count rides on Remove itself, so the toolbar is one row on a phone.
  // With nothing ticked the same button is Cancel and leaves the selection:
  // a disabled "Remove (0)" read as no way out. Operator, verbatim: "one of
  // the existing interface entities should be 'Cancel' if the user has not
  // selected any resident to remove and change once there is a resident
  // selected."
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

/** Why a row's box is disabled, where a sentence helps: a root whose subtree
 *  cannot go, or a descendant that only ever goes with its root. */
export interface SelectionControlOptions {
  /** The name of the root this row removes with, for a descendant drawn in a
   *  root's nested tree. Such a row's box is never a choice of its own. */
  readonly withRoot?: string;
  /** A reason the row cannot be selected right now, for its root. The caller
   *  draws it as visible text under `blockedReasonId(row.id)`. */
  readonly blockedBy?: string;
}

/** A real checkbox — the element itself, not a role painted on a button —
 *  named for its resident and nothing else. The box the operator sees is
 *  the label's own square (`.bulk-row-box`); the input sits over the whole
 *  44px label at zero opacity so a finger, a pointer, a keyboard and a
 *  screen reader all meet the native control. No visible words: operator,
 *  verbatim, "not a bizarre button with text, but those boxes that one can
 *  tick." */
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
  // `click`, which a finger, a pointer and the space bar all produce, and
  // which fires on a detached node where `change` would not. The model owns
  // the state; the next render sets `checked` from it, so a tap the model
  // refuses does not leave the box flipped on its own.
  input.addEventListener('click', () => {
    input.checked = selected;
    handlers.onBulkToggle?.(row.id);
  });
  const box = el('span', { className: 'bulk-row-box' });
  box.setAttribute('aria-hidden', 'true');
  label.append(input, box);
  return label;
}

/** Captures the resident id of the focused checkbox so a keyed selection
 *  rerender can restore keyboard focus to that same row. */
export function captureBulkSelectionFocus(container: HTMLElement): () => void {
  const active = container.ownerDocument.activeElement;
  // The element belongs to the container's document. Using the process-global
  // constructor is both unnecessary and wrong for another realm (and for a
  // test worker whose DOM global has already been released).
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

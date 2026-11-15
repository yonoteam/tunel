import { spawnedStatus, type SpawnedStatus } from '../model/workspaces.js';
import type { ActivityRow } from '../model/types.js';
import { el } from './parts.js';

/** What the dot says to a reader who cannot see its colour. Three phrases
 *  for three facts; the third is not a softer second. */
export const STATUS_PHRASE: Record<SpawnedStatus, string> = {
  active: 'Active',
  inactive: 'Inactive',
  unknown: 'Status unknown',
};

/** The small circle before a spawned child's name. Operator, verbatim:
 *  "Small green or red circle to the left to indicate which spawned agents
 *  are active?" Green for measured active, red for measured over, and a
 *  neutral grey where Tunel does not know — never red, which would read as
 *  a finding. The colour comes from the stylesheet's own tokens
 *  (`.status-dot.is-*`), so it follows the light and dark schemes; the
 *  words are visually hidden and nothing visible sits beside the dot. */
export function statusDot(row: ActivityRow): HTMLElement {
  const status = spawnedStatus(row);
  const dot = el('span', { className: `status-dot is-${status}` });
  dot.setAttribute('data-status-dot', status);
  dot.appendChild(el('span', { className: 'vh' }, STATUS_PHRASE[status]));
  return dot;
}

/** The row's accessible name: the phrase first, then the name, so a reader
 *  moving down a list hears the state before the label. */
export function statusLabel(row: ActivityRow): string {
  return `${STATUS_PHRASE[spawnedStatus(row)]}: ${spawnedName(row)}`;
}

export function spawnedName(row: ActivityRow): string {
  return row.execution_kind === 'native' && row.native_task_label
    ? `${row.native_task_label} (${row.name})` : row.name;
}

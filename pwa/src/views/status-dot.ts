import { spawnedStatus, type SpawnedStatus } from '../model/workspaces.js';
import type { ActivityRow } from '../model/types.js';
import { el } from './parts.js';

/** Provide text for colour-independent status. Unknown means activity has not
 * been established, rather than inactivity. */
export const STATUS_PHRASE: Record<SpawnedStatus, string> = {
  active: 'Active',
  inactive: 'Inactive',
  unknown: 'Status unknown',
};

/** The status dot is green for measured activity, red for measured inactivity,
 * and grey when activity is unknown. Red would falsely imply confirmed
 * inactivity. Use `.status-dot.is-*` colour tokens for light and dark schemes and
 * visually hidden words for accessibility without a visible label beside the
 * dot. */
export function statusDot(row: ActivityRow): HTMLElement {
  const status = spawnedStatus(row);
  const dot = el('span', { className: `status-dot is-${status}` });
  dot.setAttribute('data-status-dot', status);
  dot.appendChild(el('span', { className: 'vh' }, STATUS_PHRASE[status]));
  return dot;
}

/** Put status before the child name so list navigation announces the state
 * first. */
export function statusLabel(row: ActivityRow): string {
  return `${STATUS_PHRASE[spawnedStatus(row)]}: ${spawnedName(row)}`;
}

export function spawnedName(row: ActivityRow): string {
  return row.execution_kind === 'native' && row.native_task_label
    ? `${row.native_task_label} (${row.name})` : row.name;
}

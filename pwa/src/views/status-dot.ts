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

/** What the dot shows. Active is green and unknown is the grey ring. A
 *  finished sub-agent is a filled grey dot: it is neither failed nor unknown.
 *  Red is only for Failed. */
export type DotKind = 'active' | 'unknown' | 'finished' | 'failed';

export function dotKind(row: ActivityRow): DotKind {
  const status = spawnedStatus(row);
  if (status !== 'inactive') return status;
  return row.execution_kind === 'native' && row.native_state === 'failed' ? 'failed' : 'finished';
}

/** The word the dot carries for assistive technology. */
export function dotWord(row: ActivityRow): string {
  switch (dotKind(row)) {
    case 'active': return STATUS_PHRASE.active;
    case 'unknown': return STATUS_PHRASE.unknown;
    case 'failed': return 'Failed';
    default:
      if (row.execution_kind === 'native') {
        return row.native_state === 'completed' ? 'Finished' : 'Stopped';
      }
      return row.state === 'handed-off' ? 'Handed off' : 'Stopped';
  }
}

/** The status dot is green for measured activity, grey and filled when the
 * sub-agent has finished, red for Failed, and a grey ring when activity is
 * unknown. Use `.status-dot.is-*` colour tokens for light and dark schemes and
 * visually hidden words for accessibility without a visible label beside the
 * dot. */
export function statusDot(row: ActivityRow): HTMLElement {
  const kind = dotKind(row);
  const dot = el('span', { className: `status-dot is-${kind}` });
  dot.setAttribute('data-status-dot', kind);
  dot.appendChild(el('span', { className: 'vh' }, dotWord(row)));
  return dot;
}

/** Put status before the child name so list navigation announces the state
 * first. */
export function statusLabel(row: ActivityRow): string {
  return `${dotWord(row)}: ${spawnedName(row)}`;
}

export function spawnedName(row: ActivityRow): string {
  return row.execution_kind === 'native' && row.native_task_label
    ? `${row.native_task_label} (${row.name})` : row.name;
}

import type { ActivityRow } from '../../src/model/types.js';
import type { Handlers, ListView, ModelRow } from '../../src/views/types.js';
import type { DeployOverlayView } from '../../src/views/deploy.js';
import type { RootOverlayView } from '../../src/views/root-card.js';
import { renderWorkspaces } from '../../src/views/workspaces.js';
import { residentDisplayName } from '../../src/views/parts.js';
import { activityRow } from './activity-row.js';

/** The row a test describes as a plain `ModelRow`, as the live landing is given it: one workspace
 *  per folder, the resident's own name. */
export function asActivity(m: ModelRow): ActivityRow {
  const dir = m.dir ?? m.id;
  return activityRow(m.id, {
    ...m,
    name: residentDisplayName(m),
    workspace_id: dir,
    workspace_label: residentDisplayName({ id: m.id, dir }),
  });
}

export function renderLanding(
  root: HTMLElement, models: readonly ModelRow[], connState: string, h: Handlers,
  notice?: string, _buildId?: string, now: number = Date.now(),
  list?: ListView, deploy?: DeployOverlayView, rootCommand?: RootOverlayView,
): void {
  renderWorkspaces(root, models.map(asActivity), h, { connState, notice, now, list, deploy, root: rootCommand });
}

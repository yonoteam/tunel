import { groupWorkspaces, workspaceRoute } from '../model/workspaces.js';
import type { ActivityRow, DiskWarning, WorkspaceGroup } from '../model/types.js';
import type { BulkRemovalState } from '../model/bulk-removal.js';
import { dismissible, el, metaLine, stateWord } from './parts.js';
import { gearIcon, notificationButton, renderHomeFeedback, warnIcon } from './list.js';
import { renderDeployCard, type DeployOverlayView } from './deploy.js';
import { renderRootSlot, type RootOverlayView } from './root-card.js';
import type { Handlers, ListView } from './types.js';
import {
  blockedReasonId, bulkOutcomeText, captureBulkSelectionFocus, renderBulkRemovalControls, renderBulkSelectionControl,
} from './bulk-removal.js';
import { closureBlocker, removalClosure } from '../model/bulk-removal.js';
import { descendants } from '../model/workspaces.js';

export interface WorkspacesViewOptions {
  readonly warnings?: readonly DiskWarning[];
  readonly connState?: string;
  /** A launch outcome to report. `key` is the launch's nonce, so dismissing
   *  one launch's line never hides the next one's; a plain string is keyed by
   *  its own text. */
  readonly notice?: string | { readonly text: string; readonly key: string };
  readonly list?: ListView;
  readonly deploy?: DeployOverlayView;
  /** A root command waiting on the operator, or what became of it. */
  readonly root?: RootOverlayView;
  readonly now?: number;
  readonly bulkRemoval?: BulkRemovalState;
  readonly allModels?: readonly ActivityRow[];
  readonly canCommitBulk?: boolean;
}

interface HomeShellSlots {
  readonly shell: HTMLElement;
  readonly top: HTMLElement;
  readonly deploy: HTMLElement;
  readonly root: HTMLElement;
  readonly feedback: HTMLElement;
  readonly content: HTMLElement;
}

/** The workspace landing's persistent shell. In particular the deploy card
 *  stays attached to its slot across activity refreshes, retaining an entered
 *  PIN and its focus exactly as the flat list did. */
function ensureHomeShell(root: HTMLElement): HomeShellSlots {
  let shell = root.querySelector('[data-home-shell]') as HTMLElement | null;
  if (!shell) {
    shell = el('main', { className: 'workspaces-shell' });
    shell.setAttribute('data-home-shell', '');
    const top = el('div', { className: 'home-slot home-top-slot' });
    top.setAttribute('data-home-top', '');
    const deploy = el('div', { className: 'home-slot home-deploy-slot' });
    deploy.setAttribute('data-home-deploy', '');
    // Below the deploy card when both are waiting: two root-level approvals,
    // each with its own record, one above the other.
    const rootSlot = el('div', { className: 'home-slot home-root-slot' });
    rootSlot.setAttribute('data-home-root', '');
    rootSlot.setAttribute('data-root-slot', '');
    const feedback = el('div', { className: 'home-slot home-feedback-slot' });
    feedback.setAttribute('data-home-feedback', '');
    const content = el('div', { className: 'home-slot home-content-slot' });
    content.setAttribute('data-home-content', '');
    shell.append(top, deploy, rootSlot, feedback, content);
    root.replaceChildren(shell);
  }
  shell.setAttribute('data-workspaces-shell', '');
  shell.setAttribute('data-compact', 'true');
  return {
    shell,
    top: shell.querySelector('[data-home-top]') as HTMLElement,
    deploy: shell.querySelector('[data-home-deploy]') as HTMLElement,
    root: shell.querySelector('[data-home-root]') as HTMLElement,
    feedback: shell.querySelector('[data-home-feedback]') as HTMLElement,
    content: shell.querySelector('[data-home-content]') as HTMLElement,
  };
}

function renderHomeDeploy(
  slot: HTMLElement, deploy: DeployOverlayView | undefined, handlers: Handlers, now: number,
): void {
  const previous = slot.querySelector('[data-deploy-request]') as HTMLElement | null;
  const node = deploy ? renderDeployCard(deploy.card, handlers, {
    result: deploy.result, verifying: deploy.verifying, pinError: deploy.pinError, checking: deploy.checking,
    now, previous,
  }) : null;
  if (node === previous) return;
  slot.replaceChildren();
  if (node) slot.appendChild(node);
}

/** A red line with the warn icon and the dismiss control, or null once the
 *  operator has dismissed `key`. */
function haltBanner(text: string, marker: string, key: string): HTMLElement | null {
  const line = el('div', { className: 'statusbanner is-halt' });
  line.setAttribute(marker, '');
  line.setAttribute('role', 'status');
  line.appendChild(warnIcon());
  line.appendChild(el('div', { className: 's-main' }, text));
  return dismissible(line, key);
}

function renderHomeFeedbackSlot(
  slot: HTMLElement, models: readonly ActivityRow[], list: ListView | undefined,
  now: number, notice?: WorkspacesViewOptions['notice'],
  bulk?: { readonly state: BulkRemovalState | undefined; readonly rows: readonly ActivityRow[] },
): void {
  const previous = slot.querySelector('[data-refusals]') as HTMLElement | null;
  const state = list ?? { editing: false, confirming: null, notify: new Set<string>() };
  const nodes = renderHomeFeedback(models, state, now, previous);
  slot.replaceChildren();
  if (notice !== undefined) {
    const { text, key } = typeof notice === 'string' ? { text: notice, key: notice } : notice;
    const line = haltBanner(text, 'data-launch-notice', `launch:${key}`);
    if (line) slot.appendChild(line);
  }
  // A settled removal reports here once the selection is gone; while it is
  // still open, the toolbar's own status line carries the outcome.
  const request = bulk?.state?.request;
  const text = bulk?.state && !bulk.state.active && request
    ? bulkOutcomeText(bulk.state, bulk.rows) : undefined;
  if (text !== undefined && request) {
    const line = haltBanner(text, 'data-bulk-outcome', `bulk:${request.nonce}`);
    if (line) slot.appendChild(line);
  }
  slot.append(...nodes);
}

/** The harness in words, and who serves its model where that is not the
 *  harness's own vendor: `Codex · Ollama`. */
const harnessName = (harness: string, provider?: string): string => {
  const name = harness === 'codex' ? 'Codex' : 'Claude Code';
  return provider === 'ollama' ? `${name} · Ollama` : name;
};

function residentMeta(row: ActivityRow): string[] {
  const values = [harnessName(row.harness, row.provider)];
  if (row.capabilities.coordinator) values.push('Coordinator');
  values.push(stateWord(row.state));
  if (row.origin === 'tunel-spawned') values.push('Spawned');
  else if (row.origin === 'native') values.push('Native');
  if (row.pending_approvals) values.push('waiting for you');
  return values;
}

/** The landing's one selection scope. Every workspace card reads it, so a
 *  stopped resident is selectable wherever its card is — which is what "one
 *  Edit for all" means. */
const ALL_SCOPE = { kind: 'all' } as const;

function residentEntry(
  row: ActivityRow, handlers: Handlers, className = '', notify = false, linkLost = false,
  selection?: { state: BulkRemovalState; allRows: readonly ActivityRow[] },
): HTMLElement {
  const entry = el('div', { className: `workspace-resident${className ? ` ${className}` : ''}` });
  entry.setAttribute('data-resident', row.id);
  const main = el('div', { className: 'workspace-resident-main' });
  if (selection) {
    entry.classList.add('is-selecting');
    entry.appendChild(renderBulkSelectionControl(
      row, ALL_SCOPE, selection.allRows, selection.state, handlers,
      { blockedBy: rootBlocker(row, selection) },
    ));
  }
  main.appendChild(residentName(row, handlers, selection !== undefined));
  const metadata = metaLine([...residentMeta(row), ...selectionMeta(row, selection)]);
  metadata.setAttribute('data-resident-meta', row.id);
  main.appendChild(metadata);
  if (row.state === 'stopped' && row.reason) {
    const reason = el('div', { className: 'reasonline' });
    reason.setAttribute('data-resident-reason', row.id);
    reason.append(warnIcon(), el('span', {}, row.reason));
    main.appendChild(reason);
  }
  const blocker = selection ? blockerLine(row, selection) : null;
  if (blocker) main.appendChild(blocker);
  entry.appendChild(main);
  if (!selection) entry.appendChild(notificationButton(row, notify, linkLost, handlers));
  return entry;
}

/** The resident's name: the button that opens it, or — while a selection is
 *  open and a tap means "select" — the same words as plain text, which can
 *  sit tight above the meta line without being a control too small to tap. */
function residentName(row: ActivityRow, handlers: Handlers, selecting: boolean): HTMLElement {
  if (selecting) {
    const name = el('span', { className: 'resident-name' }, row.name);
    name.setAttribute('data-resident-open', row.id);
    return name;
  }
  const open = el('button', { className: 'resident-name' }, row.name) as HTMLButtonElement;
  open.setAttribute('data-resident-open', row.id);
  open.setAttribute('aria-label', `Open ${row.name}`);
  open.addEventListener('click', () => handlers.onOpenModel(row.id));
  return open;
}

/** Only a stopped top-level resident can be removed, so only one says what
 *  goes with it; a running root's sub-agents stay where they live, in its
 *  Spawned pane. */
export function stoppedRoot(row: ActivityRow): boolean {
  return row.parent_id === undefined && row.state === 'stopped' && row.execution_kind === 'independent';
}

/** Why a stopped root's box is disabled, for the reason beside it. Only a
 *  root that is otherwise removable gets a sentence: a running root's box is
 *  disabled on its state alone, as it always was. */
function rootBlocker(
  row: ActivityRow, selection: { state: BulkRemovalState; allRows: readonly ActivityRow[] },
): string | undefined {
  if (!stoppedRoot(row)) return undefined;
  return closureBlocker(selection.allRows, row);
}

/** What the meta line adds while a selection is open: how many sub-agents a
 *  removable root takes with it (they are not listed), or that a running
 *  root has to be stopped first. */
function selectionMeta(
  row: ActivityRow, selection: { state: BulkRemovalState; allRows: readonly ActivityRow[] } | undefined,
): string[] {
  if (!selection) return [];
  if (row.parent_id === undefined && row.execution_kind === 'independent' && row.state === 'running') {
    return ['stop it to remove'];
  }
  if (!stoppedRoot(row) || rootBlocker(row, selection) !== undefined) return [];
  const n = removalClosure(selection.allRows, row.id).length - 1;
  return n > 0 ? [`removes ${n} sub\u2011agent${n === 1 ? '' : 's'} too`] : [];
}

/** The blocking sentence as visible text, with the descendant's name quoted
 *  whole — a name may hold a space, so it is matched against the tree rather
 *  than cut at the first word. */
function blockerLine(
  row: ActivityRow, selection: { state: BulkRemovalState; allRows: readonly ActivityRow[] },
): HTMLElement | null {
  const reason = rootBlocker(row, selection);
  if (reason === undefined) return null;
  const named = descendants(selection.allRows, row.id)
    .map((descendant) => descendant.name)
    .filter((name) => reason.startsWith(`${name} `))
    .sort((a, b) => b.length - a.length)[0];
  const sentence = named !== undefined
    ? `“${named}”${reason.slice(named.length)}`
    : reason.charAt(0).toLowerCase() + reason.slice(1);
  const line = el('div', { className: 'resident-meta resident-blocked' }, `Can’t remove: ${sentence}`);
  line.id = blockedReasonId(row.id);
  line.setAttribute('data-bulk-blocker', row.id);
  return line;
}

function indicator(kind: 'residents' | 'spawned' | 'stopped', count: number): HTMLElement {
  const tone = kind === 'residents' ? 'green' : kind === 'spawned' ? 'yellow' : 'red';
  const element = el('span', { className: `workspace-indicator tone-${tone}` });
  element.setAttribute('data-indicator', kind);
  element.setAttribute('data-tone', tone);
  element.append(el('span', { className: 'indicator-label' }, kind === 'residents'
    ? 'Residents' : kind === 'spawned' ? 'Spawned' : 'Stopped'));
  element.append(el('span', { className: 'indicator-count' }, String(count)));
  return element;
}

function workspaceCard(
  workspace: WorkspaceGroup, handlers: Handlers, notify: ReadonlySet<string>, linkLost: boolean,
  selection: { state: BulkRemovalState; allRows: readonly ActivityRow[] } | undefined,
): HTMLElement {
  const card = el('section', { className: 'workspace-card' });
  card.setAttribute('data-workspace', workspace.id);
  const heading = el('div', { className: 'workspace-heading' });
  const route = workspaceRoute(workspace);
  // While the landing is in its selection state the whole-card routes are
  // withheld: a tap then means "select", and a card that also opened a
  // conversation would take the operator away from the list they are editing.
  if (!selection && route.kind === 'direct') {
    const open = el('button', { className: 'rowhit' }) as HTMLButtonElement;
    open.setAttribute('data-workspace-direct', workspace.id);
    open.setAttribute('aria-label', `Open ${workspace.residents[0]!.name} in ${workspace.label}`);
    open.addEventListener('click', () => handlers.onOpenModel(route.modelId));
    card.appendChild(open);
  }
  heading.appendChild(el('h2', { className: 'workspace-label' }, workspace.label));

  const counts = el('div', { className: 'workspace-indicators' });
  // A pill counting nothing says nothing, so it is not drawn.
  for (const kind of ['residents', 'spawned', 'stopped'] as const) {
    if (workspace.counts[kind] > 0) counts.append(indicator(kind, workspace.counts[kind]));
  }
  heading.appendChild(counts);
  card.appendChild(heading);

  // The rows a card lists: inline cards all of them, direct cards their one.
  if (route.kind === 'inline') {
    const residents = el('div', { className: 'workspace-residents-inline' });
    for (const row of workspace.residents) {
      residents.appendChild(residentEntry(row, handlers, '', notify.has(row.id), linkLost, selection));
    }
    card.appendChild(residents);
  } else if (route.kind === 'direct') {
    const row = workspace.residents[0]!;
    card.appendChild(residentEntry(row, handlers, '', notify.has(row.id), linkLost, selection));
  }
  return card;
}

/** A plus, drawn the way the gear is: a glyph that says "add" to a reader who
 *  can see it and nothing to one who cannot, so the control is named for
 *  both. */
function plusIcon(): SVGElement {
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('aria-hidden', 'true');
  svg.setAttribute('class', 'i');
  const path = document.createElementNS('http://www.w3.org/2000/svg', 'path');
  path.setAttribute('d', 'M12 5v14M5 12h14');
  svg.appendChild(path);
  return svg;
}

/** The landing's one Edit, in the top-right action area beside the gear.
 *
 *  Operator, verbatim: "why does the edit button in the landing page sin as
 *  the old 'new resident' button covering a whole row ... why 1 per workspace
 *  and not 1 for all as it was before?" So: one control, compact, never a
 *  row, and `Done` in the same place while a selection is open. Absent while
 *  the plural confirmation is up, as the Spawned pane's is — Cancel lives on
 *  the confirmation itself. */
function homeEditButton(
  handlers: Handlers, bulk: BulkRemovalState | undefined, hasResidents: boolean,
): HTMLButtonElement | null {
  const active = bulk?.active === true && bulk.scope?.kind === 'all';
  if (!hasResidents && !active) return null;
  if (active && bulk?.confirming) return null;
  const button = el('button', { className: 'home-edit-button' }, active ? 'Done' : 'Edit') as HTMLButtonElement;
  button.type = 'button';
  button.setAttribute('data-home-edit', '');
  button.style.cssText = 'flex:none;min-width:44px;height:44px;padding:0 6px;';
  if (active) {
    button.setAttribute('data-bulk-done', '');
    button.setAttribute('aria-label', 'Done editing residents');
    button.addEventListener('click', () => handlers.onBulkExit?.());
  } else {
    button.setAttribute('data-edit-residents', '');
    button.setAttribute('aria-label', 'Edit residents');
    button.addEventListener('click', () => handlers.onBulkEdit?.(ALL_SCOPE));
    button.disabled = handlers.onBulkEdit === undefined;
  }
  return button;
}

/** Compact landing composition. The workspace model alone decides grouping,
 *  status totals, and route density; this renderer only emits those decisions. */
export function renderWorkspaces(
  root: HTMLElement,
  workspaces: readonly WorkspaceGroup[] | readonly ActivityRow[],
  handlers: Handlers,
  options: WorkspacesViewOptions = {},
): void {
  const groups = workspaces.length > 0 && 'workspace_id' in workspaces[0]!
    ? groupWorkspaces(workspaces as readonly ActivityRow[])
    : workspaces as readonly WorkspaceGroup[];
  const slots = ensureHomeShell(root);
  const restoreBulkFocus = captureBulkSelectionFocus(slots.content);

  const top = el('header', { className: 'workspaces-top' });
  top.appendChild(el('div', { className: 'workspaces-brand' }, 'tunel'));
  const right = el('div', { className: 'workspaces-top-actions' });
  const linkLost = options.connState !== undefined && options.connState !== 'live';
  // Linked is the ordinary state, so it is a dot; only a lost link takes words.
  const link = linkLost
    ? el('span', { className: 'workspaces-link is-lost' }, options.connState!)
    : el('span', { className: 'workspaces-link is-linked' });
  if (!linkLost) {
    link.setAttribute('role', 'img');
    link.setAttribute('aria-label', 'Linked');
    link.appendChild(el('span', { className: 'dot' }));
  }
  link.setAttribute('data-link-state', '');
  right.appendChild(link);
  const edit = homeEditButton(handlers, options.bulkRemoval, groups.length > 0);
  if (edit) right.appendChild(edit);
  if (handlers.onOpenSettings) {
    const settings = el('button', { className: 'gear-btn workspace-settings' }) as HTMLButtonElement;
    settings.setAttribute('data-open-settings', '');
    settings.setAttribute('aria-label', 'Settings');
    settings.title = 'Settings';
    settings.appendChild(gearIcon());
    settings.addEventListener('click', () => handlers.onOpenSettings!());
    right.appendChild(settings);
  }
  top.appendChild(right);
  const toolbar = el('div', { className: 'workspaces-toolbar' });
  toolbar.appendChild(el('h1', {}, 'Workspaces'));
  // Operator, verbatim: "Why not use a '+' symbol instead of the words 'new
  // resident' in the corresponding button?" A 44px square in the position the
  // words held, named for a reader who cannot see the glyph.
  // Its geometry is the stylesheet's (`.workspace-new`): a 44px square with
  // an 8px corner — operator, verbatim, "should be more squared" — so the
  // device gate measures the rule that ships rather than a style set here.
  const launch = el('button', { className: 'btn btn--accent workspace-new' }) as HTMLButtonElement;
  launch.setAttribute('data-new-resident', '');
  launch.setAttribute('aria-label', 'New resident');
  launch.title = 'New resident';
  launch.appendChild(plusIcon());
  launch.disabled = linkLost;
  launch.addEventListener('click', () => handlers.onOpenBrowser());
  toolbar.appendChild(launch);
  const topNodes: HTMLElement[] = [top, toolbar];
  for (const warning of options.warnings ?? []) {
    const line = el('div', { className: 'statusbanner is-pending' });
    line.setAttribute('data-disk-warning', warning.path);
    line.setAttribute('role', 'status');
    line.style.cssText = 'overflow-wrap:anywhere;white-space:normal;';
    line.appendChild(warnIcon());
    line.appendChild(el('span', {}, `Low disk space at ${warning.path}: ${(warning.available_bytes / 1024 ** 3).toFixed(1)} GiB available (${(warning.available_bytes * 100 / warning.total_bytes).toFixed(1)}%). Inspect the filesystem and avoid large writes.`));
    topNodes.push(line);
  }
  // One selection toolbar for the whole landing, below the heading and above
  // the cards. Edit/Done live in the action area above, so the copies the
  // shared controls draw are removed rather than shown twice.
  const allRows = options.allModels ?? groups.flatMap((group) => group.residents);
  const selection = options.bulkRemoval?.active && options.bulkRemoval.scope?.kind === 'all'
    ? { state: options.bulkRemoval, allRows } : undefined;
  if (selection) {
    const controls = renderBulkRemovalControls(
      ALL_SCOPE, groups.flatMap((group) => group.residents), allRows, selection.state, handlers,
      options.canCommitBulk ?? true,
    );
    controls.setAttribute('data-home-bulk', '');
    controls.querySelector('[data-edit-residents]')?.remove();
    controls.querySelector('[data-bulk-done]')?.remove();
    topNodes.push(controls);
  }
  slots.top.replaceChildren(...topNodes);
  const now = options.now ?? Date.now();
  renderHomeDeploy(slots.deploy, options.deploy, handlers, now);
  renderRootSlot(slots.root, options.root, handlers);
  renderHomeFeedbackSlot(slots.feedback, groups.flatMap((group) => group.residents), options.list, now,
    options.notice, { state: options.bulkRemoval, rows: allRows });
  slots.content.replaceChildren();

  const list = el('div', { className: 'workspace-list' });
  list.setAttribute('aria-label', 'Workspaces');
  const notify = options.list?.notify ?? new Set<string>();
  for (const group of groups) list.appendChild(workspaceCard(group, handlers, notify, linkLost, selection));
  slots.content.appendChild(list);

  if (groups.length === 0) slots.content.appendChild(el('p', { className: 'workspace-empty' }, 'No sessions yet. Tap + to start one.'));
  restoreBulkFocus();
}

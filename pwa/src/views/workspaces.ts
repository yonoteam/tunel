import { linkIndicator } from './link-indicator.js';
import { groupWorkspaces, workspaceRoute } from '../model/workspaces.js';
import type { ActivityRow, DiskWarning, WorkspaceGroup } from '../model/types.js';
import type { BulkRemovalState } from '../model/bulk-removal.js';
import { dismissible, el, metaLine, stateWord, topBar, unfold } from './parts.js';
import { rowReasonSentence } from '../model/server-words.js';
import { EXPLAIN_LEAD } from '../model/trace-words.js';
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
  readonly recording?: boolean;
  /** Key launch dismissal by nonce so one outcome cannot hide the next.
   * Legacy string notices use their own text as the key. */
  readonly notice?: string | { readonly text: string; readonly key: string; readonly detail?: string };
  readonly list?: ListView;
  readonly deploy?: DeployOverlayView;
  /** Pending root-command approval or its outcome. */
  readonly root?: RootOverlayView;
  readonly now?: number;
  readonly bulkRemoval?: BulkRemovalState;
  readonly allModels?: readonly ActivityRow[];
  readonly canCommitBulk?: boolean;
}

interface HomeShellSlots {
  readonly shell: HTMLElement;
  /** The bar's trailing controls: the link indicator, Edit and Settings. */
  readonly actions: HTMLElement;
  readonly top: HTMLElement;
  readonly deploy: HTMLElement;
  readonly root: HTMLElement;
  readonly feedback: HTMLElement;
  readonly content: HTMLElement;
}

/** The landing shell and deploy slot persist across activity refreshes so an
 * entered PIN and focus remain on the attached card. */
function ensureHomeShell(root: HTMLElement): HomeShellSlots {
  let shell = root.querySelector('[data-home-shell]') as HTMLElement | null;
  if (!shell) {
    // The conversation's fixed column: "Tunel" and its actions in the bar,
    // the rest in the one body that scrolls below it.
    shell = el('main', { className: 'session-column workspaces-shell' });
    shell.setAttribute('data-home-shell', '');
    const actions = el('div', { className: 'workspaces-top-actions' });
    actions.setAttribute('data-home-actions', '');
    shell.appendChild(topBar({ title: el('div', { className: 'workspaces-brand' }, 'Tunel'), trailing: [actions] }));
    const body = el('div', { className: 'screen-body workspaces-body' });
    const top = el('div', { className: 'home-slot home-top-slot' });
    top.setAttribute('data-home-top', '');
    const deploy = el('div', { className: 'home-slot home-deploy-slot' });
    deploy.setAttribute('data-home-deploy', '');
    // Keep root-command approval below deploy approval when both are
    // pending, with a separate record and card for each.
    const rootSlot = el('div', { className: 'home-slot home-root-slot' });
    rootSlot.setAttribute('data-home-root', '');
    rootSlot.setAttribute('data-root-slot', '');
    const feedback = el('div', { className: 'home-slot home-feedback-slot' });
    feedback.setAttribute('data-home-feedback', '');
    const content = el('div', { className: 'home-slot home-content-slot' });
    content.setAttribute('data-home-content', '');
    body.append(top, deploy, rootSlot, feedback, content);
    shell.appendChild(body);
    root.replaceChildren(shell);
  }
  shell.setAttribute('data-workspaces-shell', '');
  shell.setAttribute('data-compact', 'true');
  return {
    shell,
    actions: shell.querySelector('[data-home-actions]') as HTMLElement,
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
    declining: deploy.declining, approved: deploy.approved,
    now, previous,
  }) : null;
  if (node === previous) return;
  slot.replaceChildren();
  if (node) slot.appendChild(node);
}

/** Return null once the operator has dismissed this key. A detail is the
 * server's words the line could not carry: they unfold inside `.s-main`, so
 * the dismiss control stays last. */
function haltBanner(
  text: string, marker: string, key: string, explain?: { readonly lead: string; readonly detail: string },
): HTMLElement | null {
  const line = el('div', { className: 'statusbanner is-halt' });
  line.setAttribute(marker, '');
  line.setAttribute('role', 'status');
  line.appendChild(warnIcon());
  const main = el('div', { className: 's-main' }, explain ? undefined : text);
  if (explain) main.appendChild(unfold({ key, message: text, ...explain }));
  line.appendChild(main);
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
    const { text, key, detail } = typeof notice === 'string' ? { text: notice, key: notice, detail: undefined } : notice;
    const line = haltBanner(text, 'data-launch-notice', `launch:${key}`,
      detail === undefined ? undefined : { lead: EXPLAIN_LEAD['launch-unlisted'], detail });
    if (line) slot.appendChild(line);
  }
  // After selection closes, report the removal outcome here. During
  // selection, the toolbar displays it.
  const request = bulk?.state?.request;
  const text = bulk?.state && !bulk.state.active && request
    ? bulkOutcomeText(bulk.state, bulk.rows) : undefined;
  if (text !== undefined && request) {
    const line = haltBanner(text, 'data-bulk-outcome', `bulk:${request.nonce}`);
    if (line) slot.appendChild(line);
  }
  slot.append(...nodes);
}

const DISK_WARNING_SENTENCE = 'Low disk space. Avoid large writes.';
const DISK_WARNING_LEAD = EXPLAIN_LEAD.disk;

/** One banner per low filesystem, in the landing's top slot so it precedes
 * every card, a resident the disk stopped included. Path and figures go
 * behind the disclosure. Keyed by path and level: dismissing one filesystem
 * leaves the others, and the same one reaching a worse level shows again. */
function diskWarning(warning: DiskWarning): HTMLElement | null {
  const key = `disk:${warning.path}:${warning.level}`;
  const gib = (bytes: number) => (bytes / 1024 ** 3).toFixed(1);
  const percent = (warning.available_bytes * 100 / warning.total_bytes).toFixed(1);
  const line = el('div', { className: 'statusbanner is-pending' });
  line.setAttribute('data-disk-warning', warning.path);
  line.setAttribute('role', 'status');
  line.appendChild(warnIcon());
  const main = el('div', { className: 's-main' });
  main.appendChild(unfold({
    key, message: DISK_WARNING_SENTENCE, lead: DISK_WARNING_LEAD,
    detail: `path: ${warning.path}\nfree: ${gib(warning.available_bytes)} GiB of ${gib(warning.total_bytes)} GiB (${percent}%)\nlevel: ${warning.level}`,
  }));
  line.appendChild(main);
  return dismissible(line, key);
}

const harnessName = (harness: string, provider?: string): string => {
  const name = harness === 'codex' ? 'Codex' : 'Claude';
  return provider === 'ollama' ? `${name} · Ollama` : name;
};

function residentMeta(row: ActivityRow): string[] {
  const values = [harnessName(row.harness, row.provider)];
  if (row.capabilities.coordinator) values.push('Coordinator');
  values.push(stateWord(row.state));
  if (row.origin === 'tunel-spawned') values.push('Sub-agent');
  else if (row.origin === 'native') values.push('Sub-agent');
  if (row.pending_approvals) values.push('Waiting for you');
  return values;
}

/** Workspace cards share one selection scope so Edit applies to all
 * removable residents on the landing. */
const ALL_SCOPE = { kind: 'all' } as const;

/** The lead for a row reason this build has no sentence for, written for
 * the resident the operator may paste the explanation to. */
const ROW_REASON_LEAD = EXPLAIN_LEAD['row-reason-unmapped'];

/** A resident's reason replaces its meta line: the reason first, then
 * "waiting for you" and the selection facts. A reason this build does not
 * know keeps the ordinary meta line as the disclosure's message, with the
 * server's prose behind it. */
function reasonLine(row: ActivityRow, facts: readonly string[]): HTMLElement | null {
  if (!row.reason) return null;
  const sentence = rowReasonSentence(row.reason);
  if (sentence === undefined) {
    const metadata = metaLine([...residentMeta(row), ...facts]);
    metadata.setAttribute('data-resident-meta', row.id);
    const disclosure = unfold({
      key: `row-reason:${row.id}:${row.reason}`, message: metadata, lead: ROW_REASON_LEAD, detail: row.reason,
    });
    disclosure.setAttribute('data-resident-reason', row.id);
    return disclosure;
  }
  const line = metaLine([sentence, ...(row.pending_approvals ? ['Waiting for you'] : []), ...facts]);
  line.classList.add('is-reason');
  line.setAttribute('data-resident-reason', row.id);
  return line;
}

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
  const facts = selectionMeta(row, selection);
  const reason = reasonLine(row, facts);
  if (reason) {
    main.appendChild(reason);
  } else {
    const metadata = metaLine([...residentMeta(row), ...facts]);
    metadata.setAttribute('data-resident-meta', row.id);
    main.appendChild(metadata);
  }
  const blocker = selection ? blockerLine(row, selection) : null;
  if (blocker) main.appendChild(blocker);
  entry.appendChild(main);
  if (!selection) entry.appendChild(notificationButton(row, notify, linkLost, handlers));
  return entry;
}

/** Render names as plain text during selection. A second opening control
 * would conflict with selection and create an undersized target above
 * metadata. */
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

/** Removal metadata belongs to stopped independent top-level residents. Keep
 * a running parent's sub-agents in its Spawned pane. */
export function stoppedRoot(row: ActivityRow): boolean {
  return row.parent_id === undefined && row.state === 'stopped' && row.execution_kind === 'independent';
}

/** Explain descendant blockers only for an otherwise removable root. Other
 * roots are already disabled by their own lifecycle state. */
function rootBlocker(
  row: ActivityRow, selection: { state: BulkRemovalState; allRows: readonly ActivityRow[] },
): string | undefined {
  if (!stoppedRoot(row)) return undefined;
  return closureBlocker(selection.allRows, row);
}

function selectionMeta(
  row: ActivityRow, selection: { state: BulkRemovalState; allRows: readonly ActivityRow[] } | undefined,
): string[] {
  if (!selection) return [];
  if (row.parent_id === undefined && row.execution_kind === 'independent' && row.state === 'running') {
    return ['Stop it to remove'];
  }
  if (!stoppedRoot(row) || rootBlocker(row, selection) !== undefined) return [];
  const n = removalClosure(selection.allRows, row.id).length - 1;
  return n > 0 ? [`Removes ${n} sub-agent${n === 1 ? '' : 's'} too`] : [];
}

/** The blocker line matches complete descendant names against the tree before
 * quoting them.
 * Splitting the reason at a space would truncate names containing spaces. */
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
    ? 'Residents' : kind === 'spawned' ? 'Sub-agents' : 'Stopped'));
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
  // Suppress conversation routing during selection so a selection tap cannot
  // navigate away from the list being edited.
  if (!selection && route.kind === 'direct') {
    const open = el('button', { className: 'rowhit' }) as HTMLButtonElement;
    open.setAttribute('data-workspace-direct', workspace.id);
    open.setAttribute('aria-label', `Open ${workspace.residents[0]!.name} in ${workspace.label}`);
    open.addEventListener('click', () => handlers.onOpenModel(route.modelId));
    card.appendChild(open);
  }
  heading.appendChild(el('h2', { className: 'workspace-label' }, workspace.label));

  const counts = el('div', { className: 'workspace-indicators' });
  for (const kind of ['residents', 'spawned', 'stopped'] as const) {
    if (workspace.counts[kind] > 0) counts.append(indicator(kind, workspace.counts[kind]));
  }
  heading.appendChild(counts);
  card.appendChild(heading);

  // A reason tints the whole card when the card is that one resident, and
  // only the resident's own entry when the card holds several.
  if (route.kind === 'inline') {
    const residents = el('div', { className: 'workspace-residents-inline' });
    for (const row of workspace.residents) {
      residents.appendChild(residentEntry(row, handlers, row.reason ? 'has-reason' : '', notify.has(row.id), linkLost, selection));
    }
    card.appendChild(residents);
  } else if (route.kind === 'direct') {
    const row = workspace.residents[0]!;
    if (row.reason) card.classList.add('has-reason');
    card.appendChild(residentEntry(row, handlers, '', notify.has(row.id), linkLost, selection));
  }
  return card;
}

/** Give the icon-only action an accessible name on its containing control. */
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

/** Per-workspace Edit buttons occupied a whole row each, as the New resident
 * button had. Use one compact Edit/Done control beside the gear for all
 * workspaces. Hide it during confirmation, where Cancel supplies the exit. */
function homeEditButton(
  handlers: Handlers, bulk: BulkRemovalState | undefined, hasResidents: boolean,
): HTMLButtonElement | null {
  const active = bulk?.active === true && bulk.scope?.kind === 'all';
  if (!hasResidents && !active) return null;
  if (active && bulk?.confirming) return null;
  const button = el('button', { className: 'btn--text' }, active ? 'Done' : 'Edit') as HTMLButtonElement;
  button.type = 'button';
  button.setAttribute('data-home-edit', '');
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

/** The workspace model owns grouping, status totals and routing policy.
 * Render its decisions here. */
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

  const right: HTMLElement[] = [];
  const linkLost = options.connState !== undefined && options.connState !== 'live';
  const linkSlot = slots.actions.querySelector<HTMLElement>('[data-link-slot]') ?? el('span');
  linkSlot.setAttribute('data-link-slot', '');
  linkIndicator(linkSlot, options.connState, options.recording ?? false);
  right.push(linkSlot);
  const edit = homeEditButton(handlers, options.bulkRemoval, groups.length > 0);
  if (edit) right.push(edit);
  if (handlers.onOpenSettings) {
    const settings = el('button', { className: 'icon-btn workspace-settings' }) as HTMLButtonElement;
    settings.setAttribute('data-open-settings', '');
    settings.setAttribute('aria-label', 'Settings');
    settings.title = 'Settings';
    settings.appendChild(gearIcon());
    settings.addEventListener('click', () => handlers.onOpenSettings!());
    right.push(settings);
  }
  slots.actions.replaceChildren(...right);
  const toolbar = el('div', { className: 'workspaces-toolbar' });
  toolbar.appendChild(el('h1', {}, 'Workspaces'));
  // Show a plus symbol instead of New resident text, with an accessible name. Let
  // `.workspace-new` set its 44px square and 8px corner radius so device
  // checks measure the shipped stylesheet and the required squarer corners.
  const launch = el('button', { className: 'btn btn--accent workspace-new' }) as HTMLButtonElement;
  launch.setAttribute('data-new-resident', '');
  launch.setAttribute('aria-label', 'New resident');
  launch.title = 'New resident';
  launch.appendChild(plusIcon());
  launch.disabled = linkLost;
  launch.addEventListener('click', () => handlers.onOpenBrowser());
  toolbar.appendChild(launch);
  const topNodes: HTMLElement[] = [toolbar];
  for (const warning of options.warnings ?? []) {
    const line = diskWarning(warning);
    if (line) topNodes.push(line);
  }
  // Keep one selection toolbar between heading and cards. Edit/Done already
  // appear in the header, so remove their shared-control copies.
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

  if (groups.length === 0) slots.content.appendChild(el('p', { className: 'workspace-empty' }, 'No residents yet. Tap + to start one.'));
  restoreBulkFocus();
}

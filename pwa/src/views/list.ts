import { basename, dismissible, el, relativeTime, residentDisplayName, statePill } from './parts.js';
import type { Handlers, Harness, ListView, ModelRow, Provider } from './types.js';
import { isLive } from '../state.js';
import { renderDeployCard, type DeployOverlayView } from './deploy.js';
import { renderRootSlot, type RootOverlayView } from './root-card.js';
import { renderDeployEnrollControl, type DeployEnrollView } from './deploy-enroll.js';
// Share refusal vocabulary with collection logic so accepted reasons and
// displayed wording stay consistent. The model table has no DOM dependency.
import { commandWord, refusalReason } from '../model/refusals.js';

const SVG_NS = 'http://www.w3.org/2000/svg';

/** The icon helper uses the SVG namespace. The HTML `el` helper cannot create rendering SVG nodes. */
function icon(paths: string[], className = 'i'): SVGElement {
  const svg = document.createElementNS(SVG_NS, 'svg');
  svg.setAttribute('class', className);
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('aria-hidden', 'true');
  for (const d of paths) {
    const p = document.createElementNS(SVG_NS, 'path');
    p.setAttribute('d', d);
    svg.appendChild(p);
  }
  return svg;
}

const chevronIcon = () => icon(['M9 5l7 7-7 7'], 'i chev');
export const warnIcon = (): SVGElement => icon(['M12 4.5l8.5 15h-17z', 'M12 10v4M12 16.6v.1']);
// Distinguish removal outcomes by icon shape as well as color.
const checkIcon = () => icon(['M5 12.5l4.5 4.5L19 7']);
const clockIcon = () => icon(['M12 4.2a7.8 7.8 0 100 15.6 7.8 7.8 0 000-15.6z', 'M12 7.5V12l3 2']);
const crossIcon = () => icon(['M6 6l12 12M18 6L6 18']);
export const gearIcon = () => icon([
  'M12 8.9a3.1 3.1 0 100 6.2 3.1 3.1 0 000-6.2z',
  'M19.4 13.5a7.6 7.6 0 000-3l1.8-1.4-1.9-3.2-2.1.9a7.6 7.6 0 00-2.6-1.5L14.3 3h-3.7l-.4 2.3a7.6 7.6 0 00-2.6 1.5l-2.1-.9-1.9 3.2 1.8 1.4a7.6 7.6 0 000 3l-1.8 1.4 1.9 3.2 2.1-.9a7.6 7.6 0 002.6 1.5l.4 2.3h3.7l.4-2.3a7.6 7.6 0 002.6-1.5l2.1.9 1.9-3.2z',
]);
const folderPlusIcon = () => icon(['M3 7.5A1.5 1.5 0 014.5 6h4.2l2 2.4h8.8A1.5 1.5 0 0121 9.9V18a1.5 1.5 0 01-1.5 1.5h-15A1.5 1.5 0 013 18z', 'M12 11.6v5.2M9.4 14.2h5.2']);
// Distinguish enabled notifications by fill as well as color.
const bellIcon = (on: boolean) => icon(
  [
    'M12 4.4a5 5 0 015 5v2.9l1.4 2.6a.7.7 0 01-.6 1.1H6.2a.7.7 0 01-.6-1.1L7 12.3V9.4a5 5 0 015-5z',
    'M9.9 18.3a2.2 2.2 0 004.2 0',
  ],
  `i${on ? ' is-filled' : ''}`,
);

type Forget = NonNullable<ListView['forget']>;

/** A repeated `not-found` confirms absence rather than a refused removal. */
const alreadyGone = (f: Forget) => f.result === 'not-found' && f.repeat === true;

/** The removal status text keeps actionable causes distinct. A busy server made no attempt, an in-use
 *  session is open in a terminal, and an unreachable resident may still run.
 *  The `in-use` check identifies this exact session. The `maybe-in-use` check
 *  finds only untargeted `codex resume` in its folder, which may hold this
 *  session, another one or none. Preserve that difference in certainty. */
export function forgetStatusText(f: Forget, name: string): string {
  if (f.state === 'pending') return 'Removing…';
  if (f.state === 'unacknowledged') return 'No answer — check the list.';
  switch (f.result) {
    case 'forgotten': return `Removed ${name}. Its folder is untouched.`;
    case 'running': return 'Running — stop it first, then remove it.';
    case 'starting': return 'Starting — stop it first, then remove it.';
    case 'handing-off': return 'Handing off to a terminal. Wait, then try again.';
    // The `attached` result means a process remains for a record already in
    // `stopped` or `handed-off`. "Stop first" would contradict that row and
    // repeat an action already taken. Ask the operator to wait instead.
    case 'attached': return 'A process is still attached. Wait for it to stop.';
    case 'in-use': return 'A terminal still has this session open. Close it, then try again.';
    case 'maybe-in-use':
      return 'A terminal in this folder may have a Codex session open. Close it, then try again.';
    case 'unreachable': return 'May still be running. Stop it first.';
    // Duplicate removals and unknown ids both return `not-found`. Only this
    // device's repeat flag distinguishes them, so do not describe repeats as
    // failures when the first removal succeeded.
    case 'not-found': return f.repeat
      ? 'Already gone. Nothing left to do.'
      : 'Not found — nothing to remove.';
    case 'busy': return 'Busy — nothing removed. Try again.';
    case 'failed': return 'Couldn’t remove it. Try again.';
    default: return `Failed (${f.result ?? 'unknown'}).`;
  }
}

/** Refusals requiring waiting or another action are final for this request,
 *  not pending. Include `maybe-in-use`: identity is uncertain, but the removal
 *  definitely did not occur and no further answer will arrive. Without this
 *  classification, the refusal would use pending styling and appear unresolved. */
function isDefiniteRefusal(f: Forget): boolean {
  return f.result === 'failed' || f.result === 'running' || f.result === 'starting'
    || f.result === 'handing-off' || f.result === 'attached' || f.result === 'in-use'
    || f.result === 'maybe-in-use' || f.result === 'unreachable';
}

/** The banner class treats `busy` and first `not-found` as informational: retry is possible or
 *  nothing needed removal. Repeated `not-found` confirms success. */
export function forgetBannerClass(f: Forget): string {
  if (f.state === 'pending') return 'is-pending';
  if (f.state === 'unacknowledged') return 'is-halt';
  if (f.result === 'forgotten' || alreadyGone(f)) return 'is-ok';
  if (isDefiniteRefusal(f)) return 'is-halt';
  return 'is-pending';
}

/** The outcome icons match banner tones while distinguishing missing answers. */
export function forgetBannerIcon(f: Forget): SVGElement {
  if (f.state === 'unacknowledged') return crossIcon();
  if (f.state === 'acknowledged' && (f.result === 'forgotten' || alreadyGone(f))) return checkIcon();
  if (isDefiniteRefusal(f)) return warnIcon();
  return clockIcon();
}

/** The removal status renderer exposes protocol state and result in attributes so tests and DOM diagnostics
 *  distinguish outcomes without parsing displayed sentences. */
export function renderForgetStatus(f: Forget, name: string): HTMLElement {
  const line = el('div', { className: `statusbanner ${forgetBannerClass(f)}` });
  line.setAttribute('data-forget-status', f.state);
  if (f.result !== undefined) line.setAttribute('data-forget-result', f.result);
  line.setAttribute('role', 'status');
  line.appendChild(forgetBannerIcon(f));
  line.appendChild(el('div', { className: 's-main' }, forgetStatusText(f, name)));
  return line;
}

/** Only red outcomes are dismissible. Pending and refused results share a nonce,
 *  so dismissing pending status would hide the later refusal. Success clears
 *  with the next activity map. Share keys between landing and session screens. */
export function forgetDismissible(f: Forget, banner: HTMLElement): HTMLElement | null {
  if (forgetBannerClass(f) !== 'is-halt') return banner;
  return dismissible(banner,
    `forget:${f.nonce ?? `${f.modelId}:${f.state}:${f.result ?? ''}:${f.repeat ? 'repeat' : ''}`}`);
}

/** Explain why live rows cannot be removed instead of hiding their removal
 *  controls. The server also refuses removal while live. */
function removeBtn(m: ModelRow, h: Handlers): HTMLButtonElement {
  const live = isLive(m.state);
  const name = residentDisplayName(m);
  const btn = el('button', { className: 'remove' }, live ? 'Stop first' : 'Remove') as HTMLButtonElement;
  btn.setAttribute('data-remove', m.id);
  btn.disabled = live;
  btn.setAttribute('aria-label', live
    ? `${name} is running — stop it before removing it`
    : `Remove ${name}`);
  btn.addEventListener('click', () => h.onConfirmForget(m.id));
  return btn;
}

/** Notifications are per session and device, off until requested to avoid
 *  unsolicited alerts. Disable while disconnected: the server must store and
 *  echo the choice, so a disconnected tap could not change it. */
export function notificationButton(m: ModelRow, on: boolean, linkLost: boolean, h: Handlers): HTMLButtonElement {
  const btn = el('button', { className: 'bell' }) as HTMLButtonElement;
  const name = residentDisplayName(m);
  btn.setAttribute('data-bell', on ? 'on' : 'off');
  // Expose notification state to assistive technology as well as visually.
  btn.setAttribute('aria-pressed', String(on));
  btn.setAttribute('aria-label', on ? `Stop notifying me about ${name}` : `Notify me about ${name}`);
  btn.disabled = linkLost;
  btn.appendChild(bellIcon(on));
  btn.addEventListener('click', () => h.onSetNotify(m.id, !on));
  return btn;
}

/** The home feedback renderer shares wording, outcome rules and refusal disclosure with the
 *  workspace landing. */
export function renderHomeFeedback(
  models: readonly ModelRow[], list: ListView, now: number,
  previousRefusals: HTMLElement | null = null,
): HTMLElement[] {
  const feedback: HTMLElement[] = [];
  const push = (node: HTMLElement | null) => { if (node) feedback.push(node); };
  if (list.forget && list.forget.modelId !== list.confirming) {
    const f = list.forget;
    const known = models.find((model) => model.id === f.modelId);
    const banner = renderForgetStatus(f, residentDisplayName(known ?? { id: f.modelId }));
    banner.setAttribute('data-forget-notice', '');
    push(forgetDismissible(f, banner));
  }
  if (list.frameError) {
    const text = 'Couldn’t load some updates. Retrying.';
    const line = el('div', { className: 'statusbanner is-halt' });
    line.setAttribute('data-frame-error', '');
    line.setAttribute('role', 'status');
    line.appendChild(warnIcon());
    line.appendChild(el('div', { className: 's-main' }, text));
    push(dismissible(line, `frame-error:${text}`));
  }
  if (list.refusals && list.refusals.length > 0) {
    push(refusalsBlock(list.refusals, now, previousRefusals));
  }
  if (list.canReceiveAlerts === false && list.notify.size > 0) {
    const text = 'Alerts are off. To turn them on allow notifications.';
    const line = el('div', { className: 'statusbanner is-halt' });
    line.setAttribute('data-alerts-blocked', '');
    line.setAttribute('role', 'status');
    line.appendChild(warnIcon());
    line.appendChild(el('div', { className: 's-main' }, text));
    push(dismissible(line, `alerts-blocked:${text}`));
  }
  return feedback;
}

/** Explain that removal deletes the transcript but preserves the folder and
 *  files, and permits starting another session there. Operators must understand
 *  what is lost before confirming. */
export function renderForgetConfirmation(
  m: ModelRow, h: Handlers, forget?: Forget, finishedCount = 0,
): HTMLElement {
  const name = residentDisplayName(m);
  const wrap = el('div', { className: 'sheetwrap' });
  wrap.setAttribute('data-confirm-wrap', '');
  // Clicks bubbling from inside the sheet must not dismiss it.
  wrap.addEventListener('click', (ev) => { if (ev.target === wrap) h.onConfirmForget(null); });

  const sheet = el('div', { className: 'sheet' });
  sheet.setAttribute('data-confirm-forget', m.id);
  sheet.setAttribute('role', 'dialog');
  sheet.setAttribute('aria-modal', 'true');
  sheet.appendChild(el('h3', {}, `Remove ${name}?`));
  sheet.appendChild(el('p', {}, 'This session leaves the list and its transcript is deleted.'));
  if (finishedCount > 0) {
    const line = el('p', {}, `This also removes ${finishedCount} finished sub-agents.`);
    line.setAttribute('data-finished-removal-count', '');
    sheet.appendChild(line);
  }
  sheet.appendChild(el('p', {}, `The files are untouched — ${m.dir ?? 'the working directory'} stays exactly as it is.`));
  sheet.appendChild(el('p', {}, 'You can start a new session there any time.'));

  // Display outcomes in the open sheet, then on the list after dismissal.
  const mine = forget && forget.modelId === m.id ? forget : undefined;
  if (mine) sheet.appendChild(renderForgetStatus(mine, name));

  const no = el('button', { className: 'btn btn--wide' }, 'Keep it') as HTMLButtonElement;
  no.setAttribute('data-confirm-no', '');
  no.addEventListener('click', () => h.onConfirmForget(null));
  const yes = el('button', { className: 'btn btn--wide btn--halt' }, 'Remove') as HTMLButtonElement;
  yes.setAttribute('data-confirm-yes', '');
  // Prevent duplicate removals while pending: the second may return not-found
  // after the first succeeds. Keep dismissal enabled during the default
  // twenty-second acknowledgment wait (`Conn.stopAckTimeoutMs`) so a missing
  // reply cannot trap the operator.
  yes.disabled = mine?.state === 'pending';
  yes.addEventListener('click', () => h.onForget(m.id));
  sheet.append(no, yes);

  wrap.appendChild(sheet);
  return wrap;
}

/** The refusal key includes every displayed refusal field to distinguish changed reasons.
 *  Store the key on the node so identity survives subtree replacement and
 *  unchanged disclosures retain their expanded state. */
function refusalsKey(shown: NonNullable<ListView["refusals"]>): string {
  return shown.map((r) => `${r.at}|${r.command}|${r.because}`).join(",");
}

/** The refusal block shows refusals without a session trace, such as malformed launches or unknown
 *  resident ids. Never create a trace channel from an arbitrary sender's id.
 *  Translate known command and reason words locally. Omit and do not count
 *  unknown words so the heading matches the displayed explanations.
 *
 *  Use native details to keep explanations from obscuring session rows and
 *  provide a measured touch target that opens without JavaScript. Reuse
 *  `previous` for unchanged refusals: rebuilding details closed an explanation
 *  during reading in WebKit. Only elapsed-time labels need refreshing. */
function refusalsBlock(
  refused: NonNullable<ListView["refusals"]>, now: number, previous: HTMLElement | null,
): HTMLElement | null {
  const shown = refused.filter((r) => commandWord(r.command) && refusalReason(r.because));
  if (shown.length === 0) return null;
  const key = refusalsKey(shown);

  if (previous && previous.getAttribute("data-refusals-key") === key) {
    const times = previous.querySelectorAll("[data-refusal-when]");
    shown.forEach((r, i) => { times[i]!.textContent = relativeTime(r.at, now); });
    return previous;
  }

  const block = el("div", { className: "refusals" });
  block.setAttribute("data-refusals", String(shown.length));
  block.setAttribute("data-refusals-key", key);
  block.setAttribute("role", "status");
  block.style.padding = "0.25rem 1rem 0";

  const head = el("div", { className: "sectionhead" });
  head.appendChild(warnIcon());
  const heading = el("span", { className: "eyebrow" },
    `${shown.length} command${shown.length === 1 ? "" : "s"} refused`);
  heading.setAttribute("data-refusals-heading", "");
  head.appendChild(heading);
  block.appendChild(head);
  // Place dismissal on the heading row. Keep the set hidden until its key changes.
  if (!dismissible(block, `refusals:${key}`)) return null;
  head.appendChild(block.querySelector('[data-dismiss]')!);

  for (const r of shown) {
    const entry = document.createElement("details");
    entry.className = "refusal";
    entry.setAttribute("data-refusal", r.command);
    entry.setAttribute("data-refusal-because", r.because);

    const summary = document.createElement("summary");
    // Keep geometry with the other inline row styles. Do not set `display:flex`:
    // it removes the native triangle that identifies an expandable summary
    // and rotates with its open state.
    summary.style.minHeight = "44px";
    summary.style.padding = "11px 0";
    summary.style.cursor = "pointer";
    summary.appendChild(el("span", {}, commandWord(r.command)!));
    summary.appendChild(el("span", {}, " · "));
    // Refresh relative age separately while preserving the disclosure node.
    const when = el("span", {}, relativeTime(r.at, now));
    when.setAttribute("data-refusal-when", "");
    summary.appendChild(when);
    entry.appendChild(summary);

    const why = el("div", {}, refusalReason(r.because)!);
    why.setAttribute("data-refusal-why", "");
    why.style.paddingBottom = "0.5rem";
    why.style.color = "var(--ink-2)";
    why.style.overflowWrap = "anywhere";
    entry.appendChild(why);

    block.appendChild(entry);
  }
  return block;
}

/** Identify the harness in words, without requiring color perception or opening
 *  the session. Badges are labels, not independent controls: the row's hit
 *  area receives taps. Do not opt them into interactive target selectors.
 *  Exhaust the harness union so each added harness requires a label. */
function harnessLabel(harness: Harness): string {
  switch (harness) {
    case 'claude-code': return 'Claude';
    case 'codex': return 'Codex';
  }
}

/** Qualify the harness when its model uses a different provider. */
export function harnessBadgeText(harness: Harness, provider?: Provider): string {
  return provider === 'ollama' ? `${harnessLabel(harness)} · Ollama` : harnessLabel(harness);
}

function harnessBadge(harness: Harness, provider?: Provider): HTMLElement {
  const badge = el('span', { className: 'harnessbadge' }, harnessBadgeText(harness, provider));
  badge.setAttribute('data-harness', harness);
  // Keep badge geometry with the other inline row styles used in layout checks.
  badge.style.flex = 'none';
  badge.style.fontSize = '10.5px';
  badge.style.fontWeight = '600';
  badge.style.letterSpacing = '.02em';
  badge.style.padding = '1px 6px';
  badge.style.borderRadius = '999px';
  badge.style.background = 'var(--surface-3)';
  badge.style.color = 'var(--ink-2)';
  return badge;
}

/** The model tag preserves reported model ids and case so the paid model remains identifiable.
 *  Omit missing values, including from older shims, instead of implying an
 *  empty reported name. Like the harness badge, this is a label under the row's
 *  hit area, not an independent control for target checks. */
function harnessModelTag(harnessModel: string | undefined): HTMLElement | null {
  if (harnessModel === undefined || harnessModel === '') return null;
  const tag = el('span', { className: 'modeltag' }, harnessModel);
  tag.setAttribute('data-row-harness-model', harnessModel);
  // Keep model-tag styling beside the badge's inline geometry.
  tag.style.flex = 'none';
  tag.style.fontSize = '10.5px';
  tag.style.fontWeight = '500';
  tag.style.letterSpacing = '.02em';
  tag.style.color = 'var(--muted)';
  return tag;
}

function rowEl(m: ModelRow, now: number, linkLost: boolean, editing: boolean, notifyOn: boolean, h: Handlers): HTMLElement {
  const row = el('div', { className: `row${isLive(m.state) ? ' is-running' : ''}${m.reason ? ' is-flagged' : ''}` });
  row.setAttribute('data-model', m.id);
  // Distinguish requests awaiting the operator from model thinking. Keep the
  // question in the trace and expose its pending count on the list row.
  if (m.pending_approvals) row.setAttribute('data-pending-approvals', String(m.pending_approvals));

  const hit = el('button', { className: 'rowhit' });
  hit.setAttribute('aria-label', `Open ${basename(m.dir, m.id)}`);
  hit.addEventListener('click', () => h.onOpenModel(m.id));
  row.appendChild(hit);

  const main = el('div', { className: 'main' });
  // Share the name line with the qualifying harness badge to keep rows compact.
  const nameline = el('div', { className: 'nameline' });
  nameline.style.display = 'flex';
  nameline.style.alignItems = 'baseline';
  nameline.style.gap = '6px';
  nameline.style.minWidth = '0';
  const name = el('div', { className: 'name' }, basename(m.dir, m.id));
  // Truncate the folder name to keep the harness badge visible.
  name.style.minWidth = '0';
  name.style.overflow = 'hidden';
  name.style.textOverflow = 'ellipsis';
  name.style.whiteSpace = 'nowrap';
  nameline.appendChild(name);
  nameline.appendChild(harnessBadge(m.harness, m.provider));
  // Keep the model tag after the badge. Only the folder name may shrink, and
  // missing model reports add no empty tag.
  const model = harnessModelTag(m.harness_model);
  if (model) nameline.appendChild(model);
  main.appendChild(nameline);
  if (m.dir) main.appendChild(el('div', { className: 'path' }, m.dir));

  const meta = el('div', { className: 'meta' });
  // After disconnection, describe cached state as history rather than claiming
  // it still reflects the resident's current state.
  if (linkLost) meta.appendChild(el('span', { className: 'statepill' }, isLive(m.state) ? 'Was running' : 'Was stopped'));
  else meta.appendChild(statePill(m.state, m.stopping === true));
  meta.appendChild(el('span', {}, relativeTime(m.last_activity, now)));
  if (m.pending_approvals) meta.appendChild(el('span', { className: 'pending-badge' }, 'waiting for you'));
  main.appendChild(meta);

  main.appendChild(el('div', { className: 'idtag' }, m.id));

  // Show the server's reason so an unexpected stopped state can be diagnosed.
  if (m.reason) {
    const reasonLine = el('div', { className: 'reasonline' });
    reasonLine.appendChild(warnIcon());
    reasonLine.appendChild(el('span', {}, m.reason));
    main.appendChild(reasonLine);
  }

  // Show stop delays only when reported by the server's unit inspection. This
  // distinguishes a slow kill from a broken stop path without adding noise to
  // ordinary fast stops. Preserve the server's explanation.
  if (m.stopping_note) {
    const settling = el('div', { className: 'reasonline' });
    settling.setAttribute('data-stopping-note', '');
    settling.appendChild(el('span', {}, m.stopping_note));
    main.appendChild(settling);
  }

  row.appendChild(main);
  // Replace the chevron with Remove in edit mode to separate destructive
  // actions from ordinary opening. Keep the reversible notification control
  // visible in both modes because it is the row's only notification-state display.
  row.appendChild(notificationButton(m, notifyOn, linkLost, h));
  row.appendChild(editing ? removeBtn(m, h) : chevronIcon());
  return row;
}

function group(label: string, key: string, rows: ModelRow[], now: number, linkLost: boolean, editing: boolean, notify: ReadonlySet<string>, h: Handlers): HTMLElement[] {
  if (rows.length === 0) return [];
  const head = el('div', { className: 'sectionhead' });
  head.setAttribute('data-group', key);
  head.appendChild(el('span', { className: 'eyebrow' }, label));
  head.appendChild(el('span', { className: 'count' }, String(rows.length)));

  // Container classes control removal visibility through the shared stylesheet.
  const list = el('div', { className: `rows${linkLost ? ' is-stale' : ''}${editing ? ' is-editing' : ''}` });
  for (const m of rows) list.appendChild(rowEl(m, now, linkLost, editing, notify.has(m.id), h));
  return [head, list];
}

export function renderModelList(
  root: HTMLElement, models: ModelRow[], connState: string, h: Handlers,
  notice?: string, buildId?: string, now: number = Date.now(),
  list: ListView = { editing: false, confirming: null, notify: new Set() },
  deploy?: DeployOverlayView,
  // Keep the root card's slot attached across redraws to preserve PIN entry.
  rootCommand?: RootOverlayView,
): void {
  // Retain disclosure nodes before rebuilding so their native open state survives.
  const previousRefusals = root.querySelector('[data-refusals]') as HTMLElement | null;
  const previousDeploy = root.querySelector('[data-deploy-request]') as HTMLElement | null;
  // Render before touching `root` and determine reuse from returned identity.
  // Duplicating the card-key logic can disagree with the renderer, leaving a
  // fresh replacement unattached and stale content visible. Value/focus tests
  // can still pass against that untouched stale node.
  //
  // Detaching preserves details.open but loses descendant focus in checked
  // engines, including jsdom, even with immediate reattachment. Keep a reused
  // deploy card attached and rebuild only the surrounding children.
  const deployNode = deploy
    ? renderDeployCard(deploy.card, h, {
        result: deploy.result, verifying: deploy.verifying, pinError: deploy.pinError, checking: deploy.checking,
        now, previous: previousDeploy,
      })
    : null;
  const reuseDeploy = deployNode !== null && deployNode === previousDeploy;
  // Keep the root slot attached for PIN focus. Its renderer decides card reuse.
  const previousRootSlot = root.querySelector(':scope > [data-root-slot]') as HTMLElement | null;
  const reuseRootSlot = rootCommand !== undefined && previousRootSlot !== null;

  const keep = new Set<Element>();
  if (reuseDeploy) keep.add(previousDeploy!);
  if (reuseRootSlot) keep.add(previousRootSlot!);
  if (keep.size > 0) {
    for (const child of Array.from(root.children)) { if (!keep.has(child)) child.remove(); }
  } else {
    root.replaceChildren();
  }
  const linkLost = connState !== 'live';
  // Disable removal while disconnected because cached lifecycle state cannot
  // establish whether a resident is still safe to remove.
  const editing = list.editing && !linkLost;
  const confirming = editing && list.confirming !== null
    ? models.find((m) => m.id === list.confirming) ?? null
    : null;

  // Expose link state before opening sessions so Stop availability is visible.
  const header = el('div', { className: 'appbar' });
  header.style.display = 'flex';
  header.style.alignItems = 'center';
  header.style.justifyContent = 'space-between';
  header.style.gap = '0.5rem';
  header.style.padding = '0.75rem 1rem 0.5rem';
  header.appendChild(el('div', { className: 'brand' }, 'tunel'));

  // Keep Settings available on empty lists for build-id diagnosis and deploy keys.
  if (h.onOpenSettings) {
    const gear = el('button', { className: 'gear-btn' }) as HTMLButtonElement;
    gear.setAttribute('data-open-settings', '');
    // Give the icon-only control an accessible name.
    gear.setAttribute('aria-label', 'Settings');
    gear.title = 'Settings';
    gear.style.cssText = 'display:inline-flex;align-items:center;justify-content:center;'
      + 'flex:none;width:44px;height:44px;border-radius:11px;font-size:21px;color:var(--ink-2);';
    gear.appendChild(gearIcon());
    gear.addEventListener('click', () => h.onOpenSettings!());
    header.appendChild(gear);
  }

  // An empty list has nothing to edit, so omit its mode control.
  if (models.length > 0) {
    const edit = el('button', { className: 'btn btn--sm' }, editing ? 'Done' : 'Edit') as HTMLButtonElement;
    edit.setAttribute('data-edit', '');
    // Identify the mode with text and accessibility state, not color alone.
    edit.setAttribute('aria-pressed', String(editing));
    edit.disabled = linkLost;
    edit.addEventListener('click', () => h.onToggleEdit());
    header.appendChild(edit);
  }

  const chip = el('div', { className: `linkchip${linkLost ? ' is-lost' : ''}` });
  chip.style.display = 'inline-flex';
  chip.style.alignItems = 'center';
  chip.style.gap = '7px';
  chip.style.padding = '0 13px';
  chip.style.minHeight = '30px';
  chip.style.borderRadius = '999px';
  chip.style.fontSize = '13px';
  chip.style.fontWeight = '500';
  chip.style.border = `1px solid ${linkLost ? 'var(--halt)' : 'var(--line-2)'}`;
  chip.style.background = linkLost ? 'var(--halt-soft)' : 'var(--surface-2)';
  chip.style.color = linkLost ? 'var(--halt)' : 'var(--ink-2)';
  if (linkLost) chip.setAttribute('data-link-lost', '');
  const chipDot = el('span', { className: 'dot' });
  if (linkLost) chipDot.style.background = 'var(--halt)';
  chip.appendChild(chipDot);
  chip.appendChild(el('span', {}, linkLost ? connState : 'Linked'));
  header.appendChild(chip);
  // Prepend the header without moving retained cards, whose relative order remains.
  root.insertBefore(header, root.firstChild);

  // Keep the deploy block above other banners and session rows so root-install
  // approval stays prominent and sessions remain visible below it. The deploy
  // overlay is part of the list layout, without covering sessions.
  // The card was already rendered. Reinsert only a fresh node: moving a reused
  // card would lose PIN focus and deciding reuse again could disagree.
  if (deployNode && !reuseDeploy) root.insertBefore(deployNode, null);
  if (rootCommand !== undefined) {
    const slot = reuseRootSlot ? previousRootSlot! : el('div', { className: 'home-root-slot' });
    slot.setAttribute('data-root-slot', '');
    if (!reuseRootSlot) root.insertBefore(slot, null);
    renderRootSlot(slot, rootCommand, h);
  }

  // Show late launch outcomes above session rows even after the browser closes.
  if (notice !== undefined) {
    const line = el('div', { className: 'launch-notice' }, notice);
    line.setAttribute('data-launch-notice', '');
    line.setAttribute('role', 'status');
    root.appendChild(line);
  }

  // Report removal outcomes after sheet dismissal, timeout or success. A later
  // activity-map deletion cannot explain refusals or replace an explicit outcome.
  if (list.forget && list.forget.modelId !== confirming?.id) {
    const known = models.find((m) => m.id === list.forget!.modelId);
    const banner = renderForgetStatus(list.forget,
      residentDisplayName(known ?? { id: list.forget.modelId }));
    banner.setAttribute('data-forget-notice', '');
    root.appendChild(banner);
  }

  // Malformed control updates are ignored as a whole rather than partly applied.
  // Give a generic notice because parser details offer no operator action.
  // The app clears it after a later frame of that kind parses successfully.
  if (list.frameError) {
    const line = el('div', { className: 'statusbanner is-halt' });
    line.setAttribute('data-frame-error', '');
    line.setAttribute('role', 'status');
    line.appendChild(warnIcon());
    line.appendChild(el('div', { className: 's-main' },
      'Some information from the server could not be read. It will update again shortly.'));
    root.appendChild(line);
  }

  // Render refusals before the empty-list return: failed launches may have no session.
  if (list.refusals && list.refusals.length > 0) {
    const block = refusalsBlock(list.refusals, now, previousRefusals);
    if (block) root.appendChild(block);
  }

  const pad = el('div', { className: 'pad' });
  pad.style.paddingBottom = '0';
  const newBtn = el('button', { className: 'btn btn--accent btn--wide' }) as HTMLButtonElement;
  newBtn.setAttribute('data-new-session', '');
  newBtn.appendChild(folderPlusIcon());
  newBtn.appendChild(el('span', {}, 'New session'));
  newBtn.disabled = linkLost;
  newBtn.addEventListener('click', () => h.onOpenBrowser());
  pad.appendChild(newBtn);
  if (linkLost) {
    const hint = el('div', { className: 'hint is-halt' }, 'Needs a link to the server.');
    hint.style.textAlign = 'center';
    hint.style.marginTop = '7px';
    pad.appendChild(hint);
  }
  root.appendChild(pad);

  if (models.length === 0) {
    const empty = el('div', { className: 'empty' });
    const glyph = el('div', { className: 'glyph' });
    glyph.appendChild(folderPlusIcon());
    empty.appendChild(glyph);
    empty.appendChild(el('h3', {}, 'No sessions yet'));
    empty.appendChild(el('p', {}, 'A model works in a folder on the server, and you watch it here. Start one by choosing a folder.'));
    root.appendChild(empty);
    return;
  }

  // Enabled server routing does not establish that this device can receive
  // alerts. Warn once above the rows when requested alerts cannot arrive.
  // Avoid warnings for unused capabilities and dialogs requiring acknowledgment.
  if (list.canReceiveAlerts === false && list.notify.size > 0) {
    const line = el('div', { className: 'statusbanner is-halt' });
    line.setAttribute('data-alerts-blocked', '');
    line.setAttribute('role', 'status');
    line.appendChild(warnIcon());
    line.appendChild(el('div', { className: 's-main' },
      'Alerts cannot reach this phone, so a bell below will not ring on it. '
      + 'Open tunel from the Home Screen rather than a browser tab, allow '
      + 'notifications when asked, and turn a bell on again.'));
    root.appendChild(line);
  }

  // Keep stopping rows in Running until the stop marker clears. Publication
  // can occur after writing `stopped` but before clearing the marker. Moving
  // the row earlier would change its position under the operator's finger.
  const stopping = (m: ModelRow) => m.stopping === true;
  const running = models.filter((m) => isLive(m.state) || stopping(m));
  const stopped = models.filter((m) => !isLive(m.state) && !stopping(m));
  for (const node of group('Running', 'running', running, now, linkLost, editing, list.notify, h)) root.appendChild(node);
  for (const node of group('Stopped', 'stopped', stopped, now, linkLost, editing, list.notify, h)) root.appendChild(node);

  // Append the confirmation last so it overlays the list.
  if (confirming) root.appendChild(renderForgetConfirmation(confirming, h, list.forget));
}

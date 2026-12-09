import { dismissible, toneIcon, el, pathIcon, relativeTime, residentDisplayName, sheetWrap, unfold } from './parts.js';
import type { Handlers, Harness, ListView, ModelRow, Provider } from './types.js';
// Share refusal vocabulary with collection logic so accepted reasons and
// displayed wording stay consistent. The model table has no DOM dependency.
import { commandWord, refusalLabel, refusalLine, refusalSentence } from '../model/refusals.js';

export const warnIcon = (): SVGElement => toneIcon('halt');
export const gearIcon = () => pathIcon([
  'M12 8.9a3.1 3.1 0 100 6.2 3.1 3.1 0 000-6.2z',
  'M19.4 13.5a7.6 7.6 0 000-3l1.8-1.4-1.9-3.2-2.1.9a7.6 7.6 0 00-2.6-1.5L14.3 3h-3.7l-.4 2.3a7.6 7.6 0 00-2.6 1.5l-2.1-.9-1.9 3.2 1.8 1.4a7.6 7.6 0 000 3l-1.8 1.4 1.9 3.2 2.1-.9a7.6 7.6 0 002.6 1.5l.4 2.3h3.7l.4-2.3a7.6 7.6 0 002.6-1.5l2.1.9 1.9-3.2z',
]);
// Distinguish enabled notifications by fill as well as color.
const bellIcon = (on: boolean) => pathIcon(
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
  if (f.state === 'unacknowledged') return 'No answer. Check the list.';
  switch (f.result) {
    case 'forgotten': return `Removed ${name}. Its folder is untouched.`;
    case 'running': return 'It is running. Stop it first, then remove it.';
    case 'starting': return 'It is starting. Stop it first, then remove it.';
    case 'handing-off': return 'Not yet handed off. Wait, then try again.';
    // The `attached` result means a process remains for a record already in
    // `stopped` or `handed-off`. "Stop first" would contradict that row and
    // repeat an action already taken. Ask the operator to wait instead.
    case 'attached': return 'A process is still attached. Wait for it to stop.';
    case 'in-use': return 'A terminal still has this resident open. Close it, then try again.';
    case 'maybe-in-use':
      return 'A terminal in this folder may have Codex open. Close it, then try again.';
    case 'unreachable': return 'May still be running. Stop it first.';
    // Duplicate removals and unknown ids both return `not-found`. Only this
    // device's repeat flag distinguishes them, so do not describe repeats as
    // failures when the first removal succeeded.
    case 'not-found': return f.repeat
      ? 'Already gone. Nothing left to do.'
      : 'Not found. Nothing to remove.';
    case 'busy': return 'Nothing removed. Busy. Try again.';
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
  const tone = forgetBannerClass(f);
  return toneIcon(tone === 'is-halt' ? 'halt' : tone === 'is-ok' ? 'ok' : 'pending');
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

/** Notifications are per session and device, off until requested to avoid
 *  unsolicited alerts. Disable while disconnected: the server must store and
 *  echo the choice, so a disconnected tap could not change it. */
export function notificationButton(m: ModelRow, on: boolean, linkLost: boolean, h: Handlers): HTMLButtonElement {
  const btn = el('button', { className: 'icon-btn bell' }) as HTMLButtonElement;
  const name = residentDisplayName(m);
  btn.setAttribute('data-bell', on ? 'on' : 'off');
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

/** Say what is lost before confirming: the conversation is deleted and the
 *  files remain. The name heads the sheet with no question, since the red
 *  Remove button already asks it. */
export function renderForgetConfirmation(
  m: ModelRow, h: Handlers, forget?: Forget, finishedCount = 0,
): HTMLElement {
  const name = residentDisplayName(m);
  const wrap = sheetWrap('data-confirm-wrap', () => h.onConfirmForget(null));

  const sheet = el('div', { className: 'sheet' });
  sheet.setAttribute('data-confirm-forget', m.id);
  sheet.setAttribute('role', 'dialog');
  sheet.setAttribute('aria-modal', 'true');
  sheet.appendChild(el('h3', {}, name));
  sheet.appendChild(el('p', {}, 'Its conversation is deleted. Its files will remain.'));
  if (finishedCount > 0) {
    const line = el('p', {}, `This also removes ${finishedCount} finished sub-agent${finishedCount === 1 ? '' : 's'}.`);
    line.setAttribute('data-finished-removal-count', '');
    sheet.appendChild(line);
  }

  // Display outcomes in the open sheet, then on the list after dismissal.
  const mine = forget && forget.modelId === m.id ? forget : undefined;
  if (mine) sheet.appendChild(renderForgetStatus(mine, name));

  const no = el('button', { className: 'btn btn--wide' }, 'Cancel') as HTMLButtonElement;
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
 *  Each refusal uses the conversation's words: its label and when on the
 *  line, the full sentence and the wire words behind the disclosure. Omit and
 *  do not count a command or reason this build does not know, so the heading
 *  matches the refusals drawn.
 *
 *  Reuse `previous` for unchanged refusals: rebuilding a disclosure closed an
 *  explanation during reading in WebKit. Only elapsed-time labels need
 *  refreshing. */
function refusalsBlock(
  refused: NonNullable<ListView["refusals"]>, now: number, previous: HTMLElement | null,
): HTMLElement | null {
  const shown = refused.filter((r) => commandWord(r.command) && refusalSentence(r.because));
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

  const head = el("div", { className: "sectionhead" });
  head.appendChild(warnIcon());
  const heading = el("span", { className: "eyebrow" },
    `${shown.length} command${shown.length === 1 ? "" : "s"} refused`);
  heading.setAttribute("data-refusals-heading", "");
  head.appendChild(heading);
  block.appendChild(head);
  // Keep the set hidden until its key changes.
  if (!dismissible(block, `refusals:${key}`)) return null;
  head.appendChild(block.querySelector('[data-dismiss]')!);

  for (const r of shown) {
    const message = document.createDocumentFragment();
    message.append(`${refusalLabel(r.command)} · `);
    // Refresh relative age separately while preserving the disclosure node.
    const when = el("span", {}, relativeTime(r.at, now));
    when.setAttribute("data-refusal-when", "");
    message.append(when);
    const entry = unfold({
      key: `refusal:${r.at}:${r.command}:${r.because}`,
      message,
      lead: refusalLine(r.command, r.because),
      detail: `command: ${r.command}\nreason: ${r.because}`,
    });
    entry.classList.add("refusal");
    entry.setAttribute("data-refusal", r.command);
    entry.setAttribute("data-refusal-because", r.because);
    block.appendChild(entry);
  }
  return block;
}

/** Identify the harness in words, without requiring color perception.
 *  Exhaust the harness union so each added harness requires a label. */
function harnessLabel(harness: Harness): string {
  switch (harness) {
    case 'claude-code': return 'Claude';
    case 'codex': return 'Codex';
  }
}

export function harnessBadgeText(harness: Harness, provider?: Provider): string {
  return provider === 'ollama' ? `${harnessLabel(harness)} · Ollama` : harnessLabel(harness);
}

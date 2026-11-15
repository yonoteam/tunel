import { basename, dismissible, el, relativeTime, residentDisplayName, statePill } from './parts.js';
import type { Handlers, Harness, ListView, ModelRow, Provider } from './types.js';
import { isLive } from '../state.js';
import { renderDeployCard, type DeployOverlayView } from './deploy.js';
import { renderRootSlot, type RootOverlayView } from './root-card.js';
import { renderDeployEnrollControl, type DeployEnrollView } from './deploy-enroll.js';
// The one vocabulary for a refused command, read by both the slice that
// collects them and the block below that draws them. `model/refusals.ts` holds
// no DOM and imports nothing back from here, so this is a table shared rather
// than a layer crossed — and one table is the point: two copies of the words a
// person reads is how a word gets added on one side only.
import { commandWord, refusalReason } from '../model/refusals.js';

const SVG_NS = 'http://www.w3.org/2000/svg';

/** A minimal inline icon, built with the SVG namespace directly — `el()`
 *  cannot be used here because `document.createElement` on an SVG tag name
 *  produces an unknown HTML element rather than a real, rendering one. */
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
// The removal banner's per-outcome icons. State is never carried by colour
// alone anywhere in this app — the state pill's filled dot against its hollow
// ring is the same rule — so the outcomes differ in shape as well as tone.
const checkIcon = () => icon(['M5 12.5l4.5 4.5L19 7']);
const clockIcon = () => icon(['M12 4.2a7.8 7.8 0 100 15.6 7.8 7.8 0 000-15.6z', 'M12 7.5V12l3 2']);
const crossIcon = () => icon(['M6 6l12 12M18 6L6 18']);
export const gearIcon = () => icon([
  'M12 8.9a3.1 3.1 0 100 6.2 3.1 3.1 0 000-6.2z',
  'M19.4 13.5a7.6 7.6 0 000-3l1.8-1.4-1.9-3.2-2.1.9a7.6 7.6 0 00-2.6-1.5L14.3 3h-3.7l-.4 2.3a7.6 7.6 0 00-2.6 1.5l-2.1-.9-1.9 3.2 1.8 1.4a7.6 7.6 0 000 3l-1.8 1.4 1.9 3.2 2.1-.9a7.6 7.6 0 002.6 1.5l.4 2.3h3.7l.4-2.3a7.6 7.6 0 002.6-1.5l2.1.9 1.9-3.2z',
]);
const folderPlusIcon = () => icon(['M3 7.5A1.5 1.5 0 014.5 6h4.2l2 2.4h8.8A1.5 1.5 0 0121 9.9V18a1.5 1.5 0 01-1.5 1.5h-15A1.5 1.5 0 013 18z', 'M12 11.6v5.2M9.4 14.2h5.2']);
// One bell, drawn solid when this device is being woken for the session and
// hollow when it is not — the same distinction the state pill's filled dot
// makes against its ring, and for the same reason: on and off must be
// tellable apart without reading the colour.
const bellIcon = (on: boolean) => icon(
  [
    'M12 4.4a5 5 0 015 5v2.9l1.4 2.6a.7.7 0 01-.6 1.1H6.2a.7.7 0 01-.6-1.1L7 12.3V9.4a5 5 0 015-5z',
    'M9.9 18.3a2.2 2.2 0 004.2 0',
  ],
  `i${on ? ' is-filled' : ''}`,
);

type Forget = NonNullable<ListView['forget']>;

/** A `not-found` answering this device's second ask: the session is gone, and
 *  reads as gone, rather than as a removal that was turned down. */
const alreadyGone = (f: Forget) => f.result === 'not-found' && f.repeat === true;

/** What the user is told about a removal, per outcome, in the same plain,
 *  specific register the session screen uses for a stop or a resume. Every
 *  word the control plane can answer with gets a sentence of its own: `busy`,
 *  `in-use` and `unreachable` in particular are different, actionable facts —
 *  the server had no worker free and did not try, a terminal has the session
 *  open, or the server cannot yet say the resident is down — and collapsing
 *  them into one message would leave the user guessing which.
 *
 *  `maybe-in-use` is the hedged sibling of `in-use`, and the two sentences
 *  are deliberately not one. `in-use` is answered only when a terminal named
 *  this very session, so its sentence can say so flatly. `maybe-in-use` is
 *  answered when the only thing found was an untargeted `codex resume`
 *  running in the resident's own folder — which may be holding this session,
 *  another one, or nothing at all — so its sentence claims only what that
 *  check established. Softening the `in-use` sentence to cover both would
 *  make the definite case vague, which is the worse trade. */
export function forgetStatusText(f: Forget, name: string): string {
  if (f.state === 'pending') return 'Removing…';
  if (f.state === 'unacknowledged') return 'No answer — check the list.';
  switch (f.result) {
    case 'forgotten': return `Removed ${name}. Its folder is untouched.`;
    case 'running': return 'Running — stop it first, then remove it.';
    case 'starting': return 'Starting — stop it first, then remove it.';
    case 'handing-off': return 'Handing off to a terminal. Wait, then try again.';
    // Not `running`'s sentence, though the cause is a live writer in both.
    // This is answered only for a record that says `stopped` or
    // `handed-off`, so "stop it first" would send the operator to a control
    // they have already used and contradict the label on the row beside it.
    // What is here is a process the session's own record has written off, and
    // the only thing to do about it is wait.
    case 'attached': return 'A process is still attached. Wait for it to stop.';
    case 'in-use': return 'A terminal still has this session open. Close it, then try again.';
    case 'maybe-in-use':
      return 'A terminal in this folder may have a Codex session open. Close it, then try again.';
    case 'unreachable': return 'May still be running. Stop it first.';
    // The daemon answers the duplicate of a removal that is already under way
    // exactly as it answers a removal of something that was never there. Only
    // this device knows which of the two it is looking at, and telling
    // somebody there was nothing to remove — while the row leaves the list in
    // front of them — is a refusal this app would have manufactured itself.
    case 'not-found': return f.repeat
      ? 'Already gone. Nothing left to do.'
      : 'Not found — nothing to remove.';
    case 'busy': return 'Busy — nothing removed. Try again.';
    case 'failed': return 'Couldn’t remove it. Try again.';
    default: return `Failed (${f.result ?? 'unknown'}).`;
  }
}

/** A refusal that names something definite the operator still has to wait on
 *  or go act on — the session is up, a handoff is in flight, a terminal has
 *  it, or the server cannot yet confirm it is down — reads the same as a
 *  failure: a halt, not a pending state.
 *
 *  `maybe-in-use` belongs here despite hedging about *which* session the
 *  terminal holds. What is hedged is the sentence, not the outcome: the
 *  removal definitely did not happen and nothing more will arrive to change
 *  that, so it is a halt. Leaving it out would not make it invisible — an
 *  unclassified word draws the generic `Failed (…)` line under a
 *  pending tone, which reads as still waiting. */
function isDefiniteRefusal(f: Forget): boolean {
  return f.result === 'failed' || f.result === 'running' || f.result === 'starting'
    || f.result === 'handing-off' || f.result === 'attached' || f.result === 'in-use'
    || f.result === 'maybe-in-use' || f.result === 'unreachable';
}

/** Which banner tone a removal outcome reads as. `busy` and `not-found` are
 *  informational: nothing is wrong and nothing was lost, there is either
 *  something to try again or nothing that needed doing. */
export function forgetBannerClass(f: Forget): string {
  if (f.state === 'pending') return 'is-pending';
  if (f.state === 'unacknowledged') return 'is-halt';
  if (f.result === 'forgotten' || alreadyGone(f)) return 'is-ok';
  if (isDefiniteRefusal(f)) return 'is-halt';
  return 'is-pending';
}

/** Which icon a removal outcome gets, matched one-for-one with the branches
 *  above — a silent server is a cross, a completed removal a check, a refusal
 *  or a failure a warning, and anything still waiting or merely informational
 *  a clock. */
export function forgetBannerIcon(f: Forget): SVGElement {
  if (f.state === 'unacknowledged') return crossIcon();
  if (f.state === 'acknowledged' && (f.result === 'forgotten' || alreadyGone(f))) return checkIcon();
  if (isDefiniteRefusal(f)) return warnIcon();
  return clockIcon();
}

/** The outcome as a line the user can read, wherever it is being shown. The
 *  `data-` attributes carry the server's own word rather than this module's
 *  reading of it, so a test — or a log of the DOM — can tell `busy` from
 *  `failed` without matching on prose. */
export function renderForgetStatus(f: Forget, name: string): HTMLElement {
  const line = el('div', { className: `statusbanner ${forgetBannerClass(f)}` });
  line.setAttribute('data-forget-status', f.state);
  if (f.result !== undefined) line.setAttribute('data-forget-result', f.result);
  line.setAttribute('role', 'status');
  line.appendChild(forgetBannerIcon(f));
  line.appendChild(el('div', { className: 's-main' }, forgetStatusText(f, name)));
  return line;
}

/** Only a red line takes the dismiss control. A grey "Removing…" carries
 *  the same nonce as the refusal that may follow it, so a × there would hide
 *  that refusal too; a green one leaves with the next activity map anyway.
 *  Shared by the landing and the session screen so both key it alike. */
export function forgetDismissible(f: Forget, banner: HTMLElement): HTMLElement | null {
  if (forgetBannerClass(f) !== 'is-halt') return banner;
  return dismissible(banner,
    `forget:${f.nonce ?? `${f.modelId}:${f.state}:${f.result ?? ''}:${f.repeat ? 'repeat' : ''}`}`);
}

/** A row's removal control, which exists on every row in edit mode and works
 *  on only some of them. A running session cannot be removed — the control
 *  plane refuses it, and rightly — but a Remove that is simply absent from
 *  half the rows reads as a missing feature rather than as a rule. This says
 *  the rule instead, on the row it applies to. */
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

/** A row's notification control: whether this phone is woken when this
 *  session wants attention. Per session and per device, and off for anything
 *  nobody has asked about — a phone that buzzes for every resident on the
 *  server is one whose alerts stop meaning anything.
 *
 *  Withdrawn while the link is down, like Edit and New session. The choice is
 *  the server's to store and echo back, so a tap with nothing to send it over
 *  would move no bell and change nothing, which is the shape of every inert
 *  control this app has had to find the hard way. */
export function notificationButton(m: ModelRow, on: boolean, linkLost: boolean, h: Handlers): HTMLButtonElement {
  const btn = el('button', { className: 'bell' }) as HTMLButtonElement;
  const name = residentDisplayName(m);
  btn.setAttribute('data-bell', on ? 'on' : 'off');
  // The state said out loud as well as drawn, for anyone who is listening to
  // this screen rather than looking at it.
  btn.setAttribute('aria-pressed', String(on));
  btn.setAttribute('aria-label', on ? `Stop notifying me about ${name}` : `Notify me about ${name}`);
  btn.disabled = linkLost;
  btn.appendChild(bellIcon(on));
  btn.addEventListener('click', () => h.onSetNotify(m.id, !on));
  return btn;
}

/** The status lines formerly owned by the flat resident list, now drawn by
 *  the workspace landing. Keep their existing wording,
 *  outcomes, and command-refusal disclosure behavior at the new home routes. */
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

/** The confirmation. Everything irreversible in this app goes through here,
 *  and its three sentences are the whole reason it exists: what goes, what
 *  stays and where it stays, and that this is not a door closing. A user who
 *  is not sure whether Remove deletes their work will never press it; one who
 *  assumes it does not must not lose their transcript by surprise either. */
export function renderForgetConfirmation(
  m: ModelRow, h: Handlers, forget?: Forget, finishedCount = 0,
): HTMLElement {
  const name = residentDisplayName(m);
  const wrap = el('div', { className: 'sheetwrap' });
  wrap.setAttribute('data-confirm-wrap', '');
  // Only a tap that lands on the dimmed area itself, never one that started
  // inside the sheet and bubbled out of it.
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

  // While the sheet is up it is what the user is looking at, so it is where
  // the answer belongs. The list carries it instead once the sheet is gone.
  const mine = forget && forget.modelId === m.id ? forget : undefined;
  if (mine) sheet.appendChild(renderForgetStatus(mine, name));

  const no = el('button', { className: 'btn btn--wide' }, 'Keep it') as HTMLButtonElement;
  no.setAttribute('data-confirm-no', '');
  no.addEventListener('click', () => h.onConfirmForget(null));
  const yes = el('button', { className: 'btn btn--wide btn--halt' }, 'Remove') as HTMLButtonElement;
  yes.setAttribute('data-confirm-yes', '');
  // A second ask while the first is in flight sends a second signed forget
  // for a session the first one may already have taken; the ack that comes
  // back for it would then read as a failure on a removal that worked. Only
  // this one is held: the ack has ten seconds to arrive or time out, and
  // holding the way out for that long would be its own trap.
  yes.disabled = mine?.state === 'pending';
  yes.addEventListener('click', () => h.onForget(m.id));
  sheet.append(no, yes);

  wrap.appendChild(sheet);
  return wrap;
}

/** Which refusals a drawn block is about, as one string.
 *
 *  A rebuilt block is a closed disclosure, so the list must be able to tell a
 *  block that is still about the same refusals from one that is not — and the
 *  answer has to survive `replaceChildren()`, which is why it is an attribute
 *  on the node rather than a variable in this module. Every field that decides
 *  what is drawn goes in: two refusals differing only in reason must not be
 *  read as the same one.
 */
function refusalsKey(shown: NonNullable<ListView["refusals"]>): string {
  return shown.map((r) => `${r.at}|${r.command}|${r.because}`).join(",");
}

/** The commands the server turned away that have no conversation to appear in,
 *  collected where the operator already looks.
 *
 *  A refusal aimed at a session is a record in that session's trace, drawn
 *  there the way a lifecycle mark is. These named no session — a malformed
 *  `launch` is the ordinary case — or named one the registry does not hold,
 *  and a refusal will not mint a trace channel out of an id a sender chose.
 *  Left with nowhere, they were recorded and shown nowhere at all, which is
 *  the state a refusal record exists to end.
 *
 *  Every word here is this app's. The record carries two closed protocol words
 *  and no prose, precisely so that what a person reads is chosen on this side
 *  — a machine word rendered as a sentence reads as a fragment of source code
 *  in the middle of a screen. A word with no entry in the table is therefore
 *  not drawn as itself and not counted, so the heading never claims more than
 *  the lines beneath it.
 *
 *  The reason sits behind a native disclosure rather than a handler. Five open
 *  explanations at the top of the list would bury the sessions the screen is
 *  for; a `summary` opens with no JavaScript at all, so this cannot become
 *  another control that is present, wired and inert — and `summary` is one of
 *  the elements the touch-target gate actually measures, which a `div` with a
 *  click listener is not.
 *
 *  **`previous` is why an opened reason survives a redraw**, and it is not an
 *  optimisation. This view rebuilds its whole subtree, and the list is redrawn
 *  on every activity map that changes — which, with one resident working, is
 *  every few seconds. A rebuilt `details` is a closed `details`, so a reason
 *  the operator had just opened shut itself in front of them while they read
 *  it; that was measured against a real WebKit phone, not reasoned about. The
 *  node is carried across instead, which is the same shell-and-slots treatment
 *  `renderSession` and `renderBrowser` give a composer for the same reason,
 *  and the time is the one slot that goes stale. */
function refusalsBlock(
  refused: NonNullable<ListView["refusals"]>, now: number, previous: HTMLElement | null,
): HTMLElement | null {
  const shown = refused.filter((r) => commandWord(r.command) && refusalReason(r.because));
  if (shown.length === 0) return null;
  const key = refusalsKey(shown);

  // The same refusals, still on screen: keep the node, and with it whatever the
  // operator has open. Only the elapsed times have moved.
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
  // The dismiss control belongs on the heading's row, at its end; the block
  // itself is a column of disclosures. A dismissed set of refusals stays
  // hidden until a new refusal changes the key.
  if (!dismissible(block, `refusals:${key}`)) return null;
  head.appendChild(block.querySelector('[data-dismiss]')!);

  for (const r of shown) {
    const entry = document.createElement("details");
    entry.className = "refusal";
    entry.setAttribute("data-refusal", r.command);
    entry.setAttribute("data-refusal-because", r.because);

    const summary = document.createElement("summary");
    // A finger's worth of height, set here rather than in the stylesheet
    // because that is where the rest of this view's geometry a gate measures
    // already lives.
    //
    // The display is left alone deliberately. A `summary` set to `flex` loses
    // the engine's own disclosure triangle, and the line then reads as plain
    // text with nothing saying it opens — a control whose affordance is
    // invisible, which is the same failure as one that is inert. The native
    // marker also turns as it opens, which no inline style could do.
    summary.style.minHeight = "44px";
    summary.style.padding = "11px 0";
    summary.style.cursor = "pointer";
    summary.appendChild(el("span", {}, commandWord(r.command)!));
    summary.appendChild(el("span", {}, " · "));
    // Its own slot, because it is the one part of this line that goes stale
    // while the node is carried across a redraw.
    const when = el("span", {}, relativeTime(r.at, now));
    when.setAttribute("data-refusal-when", "");
    summary.appendChild(when);
    entry.appendChild(summary);

    const why = el("div", {}, refusalReason(r.because)!);
    why.setAttribute("data-refusal-why", "");
    why.style.paddingBottom = "0.5rem";
    why.style.color = "var(--ink-2)";
    // A long sentence wraps rather than running off the side of the phone.
    why.style.overflowWrap = "anywhere";
    entry.appendChild(why);

    block.appendChild(entry);
  }
  return block;
}

/** Which harness a resident is, on its row, so two sessions running under
 *  different harnesses can be told apart without opening either.
 *
 *  A label and deliberately not a control: `assertTargets` measures
 *  `button, input, a[href], summary, [role="button"], [data-tap]` against a
 *  44px touch target, and a badge that opted into any of those would be
 *  measured as something the operator can press when there is nothing behind
 *  it. Nothing inside `.main` is tappable anyway — the row's own hit area
 *  sits behind it — so opting in would also be a lie about the tap.
 *
 *  It names the harness in words rather than distinguishing the two by colour
 *  alone, which says nothing to an operator who cannot tell those colours
 *  apart and nothing at all in a screenshot.
 *
 *  Exhaustive with no fallback arm, so a third harness cannot be added
 *  without this failing to compile — which is how this line finds out it
 *  needs a word for it. */
function harnessLabel(harness: Harness): string {
  switch (harness) {
    case 'claude-code': return 'Claude';
    case 'codex': return 'Codex';
  }
}

/** The badge's words: the harness, and who serves its model where that is not
 *  the harness's own vendor. */
export function harnessBadgeText(harness: Harness, provider?: Provider): string {
  return provider === 'ollama' ? `${harnessLabel(harness)} · Ollama` : harnessLabel(harness);
}

function harnessBadge(harness: Harness, provider?: Provider): HTMLElement {
  const badge = el('span', { className: 'harnessbadge' }, harnessBadgeText(harness, provider));
  badge.setAttribute('data-harness', harness);
  // Geometry beside the rest of this view's, rather than in the stylesheet:
  // this is the file a gate measures the row from.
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

/** The AI model this resident reported running, beside the harness badge.
 *
 *  **Printed verbatim, in the case the harness reported it.** One harness
 *  answers with a full id and the other with its own display id; lower-casing
 *  or prettifying either would be this app editing a string it does not own,
 *  and the operator is reading it to know what they are paying for.
 *
 *  `null` where nothing was reported, so the caller adds nothing at all: a row
 *  from a shim older than this field is what an absent value looks like, and a
 *  blank beside the badge would read as a resident that answered with an empty
 *  name.
 *
 *  Deliberately not a control, exactly as the badge beside it is not: nothing
 *  inside `.main` is tappable — the row's own hit area sits behind it — so
 *  opting into any selector `assertTargets` measures would be a claim that
 *  there is something here to press. */
function harnessModelTag(harnessModel: string | undefined): HTMLElement | null {
  if (harnessModel === undefined || harnessModel === '') return null;
  const tag = el('span', { className: 'modeltag' }, harnessModel);
  tag.setAttribute('data-row-harness-model', harnessModel);
  // The badge's own muted register, and its geometry beside it rather than in
  // the stylesheet, for the reason the badge gives: this is the file a gate
  // measures the row from.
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
  // A resident blocked fifteen minutes on a person must not read the same as
  // one that is only thinking. The count rides the row, not a card — the
  // question itself stays in the trace.
  if (m.pending_approvals) row.setAttribute('data-pending-approvals', String(m.pending_approvals));

  const hit = el('button', { className: 'rowhit' });
  hit.setAttribute('aria-label', `Open ${basename(m.dir, m.id)}`);
  hit.addEventListener('click', () => h.onOpenModel(m.id));
  row.appendChild(hit);

  const main = el('div', { className: 'main' });
  // The folder and the harness share one line. A line of their own for a
  // single word would push apart the rows the operator is scanning, and the
  // name is what identifies a session while the badge only qualifies it.
  const nameline = el('div', { className: 'nameline' });
  nameline.style.display = 'flex';
  nameline.style.alignItems = 'baseline';
  nameline.style.gap = '6px';
  nameline.style.minWidth = '0';
  const name = el('div', { className: 'name' }, basename(m.dir, m.id));
  // A long folder name gives way to the badge rather than pushing it off the
  // row: the badge is one short word and the name is the part that truncates
  // readably.
  name.style.minWidth = '0';
  name.style.overflow = 'hidden';
  name.style.textOverflow = 'ellipsis';
  name.style.whiteSpace = 'nowrap';
  nameline.appendChild(name);
  nameline.appendChild(harnessBadge(m.harness, m.provider));
  // Which AI model the resident is running, where it has said so. After the
  // badge, so the order of what gives way is unchanged: the folder name is
  // still the only item on this line that truncates, and neither the badge nor
  // this is pushed off the row by a long one.
  //
  // A row that reported nothing shows nothing extra — absent is "not
  // reported", not a blank where a name goes, and a resident whose shim
  // predates this field is exactly what absent looks like.
  const model = harnessModelTag(m.harness_model);
  if (model) nameline.appendChild(model);
  main.appendChild(nameline);
  if (m.dir) main.appendChild(el('div', { className: 'path' }, m.dir));

  const meta = el('div', { className: 'meta' });
  // A lost link means the last thing this device heard may be stale, so a
  // "running" pill would be a live claim the app cannot back up. It reads as
  // history instead: what the state *was*, not what it confidently is now.
  if (linkLost) meta.appendChild(el('span', { className: 'statepill' }, isLive(m.state) ? 'Was running' : 'Was stopped'));
  else meta.appendChild(statePill(m.state, m.stopping === true));
  meta.appendChild(el('span', {}, relativeTime(m.last_activity, now)));
  if (m.pending_approvals) meta.appendChild(el('span', { className: 'pending-badge' }, 'waiting for you'));
  main.appendChild(meta);

  main.appendChild(el('div', { className: 'idtag' }, m.id));

  // Only where the server had something to say. A `stopped` row that can
  // account for itself is the difference between a bug the user can act on
  // and one they can only stare at.
  if (m.reason) {
    const reasonLine = el('div', { className: 'reasonline' });
    reasonLine.appendChild(warnIcon());
    reasonLine.appendChild(el('span', {}, m.reason));
    main.appendChild(reasonLine);
  }

  // Only where the server positively saw something holding a stop up. Almost
  // every stop is over in well under a second, so a line under all of them is
  // a line nobody reads — and this one has to be read: without it, a kill
  // that is working slowly and a kill switch that is broken look identical
  // from here. The server's own sentence, not one chosen here: it is the only
  // side that looked at the unit.
  if (m.stopping_note) {
    const settling = el('div', { className: 'reasonline' });
    settling.setAttribute('data-stopping-note', '');
    settling.appendChild(el('span', {}, m.stopping_note));
    main.appendChild(settling);
  }

  row.appendChild(main);
  // The trailing edge carries the bell, then one of the chevron or Remove.
  // Only that second slot alternates: the chevron is what says the row opens,
  // and in edit mode Remove takes its place rather than sitting beside it,
  // because a destructive tap a few millimetres from the one that merely opens
  // a session is how a slip becomes a deletion. The bell is neither of those —
  // it is this row's own state, worth reading in both modes, reversible by the
  // same tap that set it, and the only place the state appears at all.
  row.appendChild(notificationButton(m, notifyOn, linkLost, h));
  row.appendChild(editing ? removeBtn(m, h) : chevronIcon());
  return row;
}

function group(label: string, key: string, rows: ModelRow[], now: number, linkLost: boolean, editing: boolean, notify: Set<string>, h: Handlers): HTMLElement[] {
  if (rows.length === 0) return [];
  const head = el('div', { className: 'sectionhead' });
  head.setAttribute('data-group', key);
  head.appendChild(el('span', { className: 'eyebrow' }, label));
  head.appendChild(el('span', { className: 'count' }, String(rows.length)));

  // The stylesheet keeps `.remove` hidden until a container says otherwise,
  // so the rule lives in one place whether or not a row built one.
  const list = el('div', { className: `rows${linkLost ? ' is-stale' : ''}${editing ? ' is-editing' : ''}` });
  for (const m of rows) list.appendChild(rowEl(m, now, linkLost, editing, notify.has(m.id), h));
  return [head, list];
}

export function renderModelList(
  root: HTMLElement, models: ModelRow[], connState: string, h: Handlers,
  notice?: string, buildId?: string, now: number = Date.now(),
  list: ListView = { editing: false, confirming: null, notify: new Set() },
  // Absent on every build today — nothing upstream produces a `deploy_card`
  // yet, so no caller passes this. `renderDeployCard` still has to exist and
  // be correct ahead of that wiring, which is what its own tests are for.
  deploy?: DeployOverlayView,
  // A command a resident asked to run as root, drawn below the deploy card
  // in a slot of its own that is kept across redraws for its PIN field.
  rootCommand?: RootOverlayView,
): void {
  // Read before the subtree goes, and detached rather than destroyed: a
  // `details` the operator has opened carries that state on the node itself,
  // and this screen is rebuilt on every activity map that changes.
  const previousRefusals = root.querySelector('[data-refusals]') as HTMLElement | null;
  const previousDeploy = root.querySelector('[data-deploy-request]') as HTMLElement | null;
  // Built *before* anything below touches `root`, and only once — never a
  // second, independent check for "would this have reused" computed
  // separately from the call that actually decides it. That would be two
  // copies of the same key logic that have to be kept in sync by hand, and a
  // divergence between them is worse than either being wrong alone: it was
  // tried, and the failure mode is silent — `list.ts` correctly leaves the
  // old node in place while `renderDeployCard` builds an orphaned replacement
  // nobody appends, and every test still passes because the stale node was
  // never touched. `reuseDeploy` is therefore read off *this* call's own
  // answer, by identity, rather than recomputed. `reuseMasthead` mirrors it

  //
  // Whether it hands back its previous node untouched or builds a fresh one
  // decides which of the two wipe strategies below applies, and they are not
  // interchangeable. A `<details>` fold surviving a detach-and-reattach
  // (`refusalsBlock`, right below) is a property carried on the node itself
  // and does not care whether it was briefly out of the tree. Focus is not
  // that kind of property: every engine this was checked against (jsdom
  // included) blurs a focused descendant the instant its node leaves the
  // document, even for one synchronous instant, even when the very next line
  // puts the identical node straight back — `root.replaceChildren(...,
  // previousDeploy)` loses it exactly as surely as `previousDeploy.remove()`
  // would. So when the deploy card is being carried forward it is never
  // removed from `root` at all; only whatever does *not* survive is rebuilt
  // around it.
  const deployNode = deploy
    ? renderDeployCard(deploy.card, h, {
        result: deploy.result, verifying: deploy.verifying, pinError: deploy.pinError, checking: deploy.checking,
        now, previous: previousDeploy,
      })
    : null;
  const reuseDeploy = deployNode !== null && deployNode === previousDeploy;
  // The root card's slot is kept whole whenever it exists, so a PIN being
  // typed into it is never taken out of the document; `renderRootSlot` decides
  // inside it whether the card itself is reused.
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
  // Removal is withdrawn while the link is down, rather than offered and then
  // refused. Under a lost link every row reads as history — "Was running",
  // "Was stopped" — because the app cannot confirm what any of them is doing
  // now, and deleting a session on the strength of a state that stale is
  // exactly what that wording exists to prevent.
  const editing = list.editing && !linkLost;
  const confirming = editing && list.confirming !== null
    ? models.find((m) => m.id === list.confirming) ?? null
    : null;

  // A header carrying the brand and the link's state, so whether Stop can be
  // trusted is visible without opening anything.
  const header = el('div', { className: 'appbar' });
  header.style.display = 'flex';
  header.style.alignItems = 'center';
  header.style.justifyContent = 'space-between';
  header.style.gap = '0.5rem';
  header.style.padding = '0.75rem 1rem 0.5rem';
  header.appendChild(el('div', { className: 'brand' }, 'tunel'));

  // The way to the two administrative things that used to sit between this bar
  // and New session — the build id and the deploy key. Left of Edit, and drawn
  // whether or not there is anything in the list: unlike Edit, it has something
  // to show on an empty server, and the build id is exactly what somebody
  // reaches for when the list is empty and they are wondering why.
  if (h.onOpenSettings) {
    const gear = el('button', { className: 'gear-btn' }) as HTMLButtonElement;
    gear.setAttribute('data-open-settings', '');
    // The glyph says "settings" to a reader who can see it and nothing at all
    // to one who cannot, so the control is named for both.
    gear.setAttribute('aria-label', 'Settings');
    gear.title = 'Settings';
    gear.style.cssText = 'display:inline-flex;align-items:center;justify-content:center;'
      + 'flex:none;width:44px;height:44px;border-radius:11px;font-size:21px;color:var(--ink-2);';
    gear.appendChild(gearIcon());
    gear.addEventListener('click', () => h.onOpenSettings!());
    header.appendChild(gear);
  }

  // Only where there is something to edit. On an empty list the mode could be
  // entered and would show nothing, which is a control that does nothing.
  if (models.length > 0) {
    const edit = el('button', { className: 'btn btn--sm' }, editing ? 'Done' : 'Edit') as HTMLButtonElement;
    edit.setAttribute('data-edit', '');
    // The word changes with the mode, so which state this is in never rests
    // on the button's colour; aria-pressed says the same thing out loud.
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
  // `header` always leads. Whatever survived the wipe above kept its relative
  // order — only the *other* children were removed — so inserting before
  // whichever now sits first reproduces "header, then the deploy card if kept"
  // without special-casing it.
  root.insertBefore(header, root.firstChild);

  // The deploy card, immediately under the app bar: a block that pushes the
  // rows down rather than a floating sheet over them or a full screen of its
  // own (operator's own confirmed reading of "overlay", from drawn options,
  // 2026-08-20). It goes first, above every other banner this screen draws —
  // this is the one tap on the whole app that installs software as root, and
  // it does not compete with a launch notice or a removal outcome for the
  // top of the screen.
  //
  // `deployNode` was already built, above, before `root` was touched at all —
  // building it here a second time would mean deciding reuse twice. When
  // `reuseDeploy`, it is `previousDeploy` itself, already sitting right where
  // it belongs; inserting it again would be the exact move this whole function
  // exists to avoid.
  if (deployNode && !reuseDeploy) root.insertBefore(deployNode, null);
  if (rootCommand !== undefined) {
    const slot = reuseRootSlot ? previousRootSlot! : el('div', { className: 'home-root-slot' });
    slot.setAttribute('data-root-slot', '');
    if (!reuseRootSlot) root.insertBefore(slot, null);
    renderRootSlot(slot, rootCommand, h);
  }

  // Where a launch outcome lands when it arrives after its browser closed —
  // above the fold, directly under the header, so it's seen without scrolling
  // regardless of how many models are listed below it.
  if (notice !== undefined) {
    const line = el('div', { className: 'launch-notice' }, notice);
    line.setAttribute('data-launch-notice', '');
    line.setAttribute('role', 'status');
    root.appendChild(line);
  }

  // A removal's outcome, once the sheet that asked for it is no longer up to
  // show it — the user tapped Keep it while it was in flight, the ack timed
  // out after the mode was left, or it simply succeeded and the sheet closed
  // itself. The row leaving the list is not on its own an answer: it arrives
  // with the next activity map, which is a moment later and says nothing
  // about a removal that was refused. An outcome nobody is shown is the
  // failure this app keeps rediscovering, so there is always somewhere for
  // one to land.
  if (list.forget && list.forget.modelId !== confirming?.id) {
    const known = models.find((m) => m.id === list.forget!.modelId);
    const banner = renderForgetStatus(list.forget,
      residentDisplayName(known ?? { id: list.forget.modelId }));
    banner.setAttribute('data-forget-notice', '');
    root.appendChild(banner);
  }

  // A frame on the control channel arrived in a shape this app does not
  // know — an activity map or a notify state a version-skewed server sent
  // differently — and was ignored rather than partly applied, the way a
  // half-drawn list would be worse than a stale one. This says only that
  // something was skipped, not what: there is nothing here for the operator
  // to act on from the parser's own reason. It goes on its own the moment a
  // later frame of that kind parses cleanly (see `app.ts`), the same as the
  // removal banner above retires once its own outcome is superseded, so it
  // never pins over a screen that has since recovered.
  if (list.frameError) {
    const line = el('div', { className: 'statusbanner is-halt' });
    line.setAttribute('data-frame-error', '');
    line.setAttribute('role', 'status');
    line.appendChild(warnIcon());
    line.appendChild(el('div', { className: 's-main' },
      'Some information from the server could not be read. It will update again shortly.'));
    root.appendChild(line);
  }

  // Above the sessions and above the early return an empty list takes: the
  // ordinary refusal with no session to write into is a malformed `launch`,
  // and a server with nothing running on it is exactly where one arrives.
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

  // A bell says what the server will route. It cannot say whether anything on
  // this device can receive what is routed — and where nothing can, an alert
  // the user asked for simply never arrives. That is this app's recurring
  // failure exactly: a control that looks like it worked. So it is said, once,
  // above the rows it is about.
  //
  // Only where a bell is actually on: nagging about a capability nobody has
  // asked for is noise, and noise is what makes a real warning invisible. And
  // not a dialog — there is nothing here to acknowledge, and something to
  // dismiss on every render would be worse than the silence it replaced.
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

  // A stop in flight counts as live whatever the record says. The mark
  // outlives the record's own move — the kill confirms, the state is written,
  // and the mark is cleared after — so a publish landing in between carries
  // `stopped` beside a kill that is still running. Filing that under Stopped
  // would drop the row out from under the operator's finger mid-kill, on a
  // claim this side cannot back up.
  const stopping = (m: ModelRow) => m.stopping === true;
  const running = models.filter((m) => isLive(m.state) || stopping(m));
  const stopped = models.filter((m) => !isLive(m.state) && !stopping(m));
  for (const node of group('Running', 'running', running, now, linkLost, editing, list.notify, h)) root.appendChild(node);
  for (const node of group('Stopped', 'stopped', stopped, now, linkLost, editing, list.notify, h)) root.appendChild(node);

  // Last, so it sits over the list it is asking about rather than under it.
  if (confirming) root.appendChild(renderForgetConfirmation(confirming, h, list.forget));
}

/**
 * The root card: a resident asked to run one command as root, and the
 * operator approves it with the same slide and deploy-key PIN that approve a
 * deploy, or declines it with one tap.
 *
 * It sits on the landing in its own slot under the deploy card, and it is
 * built the way the deploy card is (`deploy.ts`): the PIN field and the slide
 * that arms it live in a node that is reused across redraws for as long as
 * the card underneath has not changed. The landing redraws on every activity
 * map that moves, and rebuilding here would drop half-typed digits and, on
 * iOS, the keyboard with them.
 *
 * What the operator reads is what runs. The command is drawn element by
 * element through `displaySafe`, so an argument with a space, an empty
 * argument, or a character that hides or reverses text cannot pass for
 * something else. What is signed is the card's raw `argv` and `cwd`, not the
 * escaped text drawn here.
 */

import { dismissible, el } from './parts.js';
import { slideToConfirm } from './slider.js';
import type { Handlers } from './types.js';
import { commandLine, folderLine, rootResultSentence, rootResultTone, ROOT_NOT_SENT } from '../model/root.js';
import { rootCommandOf, type RootCard, type RootResult } from '../model/root.js';

/** What the landing hands this view: the card, or the result that replaced
 *  it, and this device's own PIN attempt. `sessionName` is the asking
 *  resident's name when the activity map has it. */
export interface RootOverlayView {
  card: RootCard | null;
  result?: RootResult;
  verifying?: boolean;
  pinError?: boolean;
  /** An approval found no deploy key on this device. */
  noKey?: boolean;
  notSent?: string | null;
  /** This device's answer is out and unanswered. */
  inFlight?: boolean;
  /** This device's approval went out. Until the updater answers, the card
   *  shows that it is being checked in place of the slide, as the deploy
   *  card does once its approval is out. */
  approvalSent?: boolean;
  sessionName?: string;
}

const SENTENCE = {
  consequence: 'Runs as root on this computer.',
  decline: 'Decline',
  slide: 'Slide to approve',
  caption: 'Then enter the deploy PIN below',
  submit: 'Confirm PIN and run',
  wrongPin: 'Wrong PIN. Try again.',
  // The Settings screen's own sentence for the same fact.
  noKey: 'No deploy key on this device.',
  checking: 'Checking the PIN…',
};

export function rootTitle(sessionName?: string): string {
  return sessionName ? `${sessionName} asks to run as root` : 'A session asks to run as root';
}

/** The result line that replaces a card. Only a red line carries the ×, as
 *  on every other card: a green or grey line is not something to put away.
 *  Null once the operator has put a red one away. */
export function renderRootResult(r: RootResult, h?: Handlers): HTMLElement | null {
  const tone = rootResultTone(r);
  const banner = el('div', { className: `statusbanner ${tone}` });
  banner.setAttribute('data-root-result', r.outcome);
  banner.setAttribute('data-root-request', r.request_id);
  banner.setAttribute('role', 'status');
  banner.appendChild(el('div', { className: 's-main' }, rootResultSentence(r)));
  if (tone !== 'is-halt') return banner;
  const kept = dismissible(banner, `root:${r.request_id}:${r.outcome}`);
  // The × hides the line for this page; the handler remembers it for good.
  kept?.querySelector('[data-dismiss]')?.addEventListener('click', () => h?.onRootResultDismissed?.(r.request_id));
  return kept;
}

function approveSection(card: RootCard, h: Handlers): HTMLElement {
  // The one command this control can approve: the snapshot the card above it
  // was drawn from, frozen here and handed to the handler, which signs this
  // snapshot and nothing else.
  const command = rootCommandOf(card);
  const section = el('div', { className: 'deploycard-approve' });
  section.setAttribute('data-root-approve-section', '');

  const decline = el('button', { className: 'btn btn--wide' }, SENTENCE.decline) as HTMLButtonElement;
  decline.type = 'button';
  decline.setAttribute('data-root-decline', '');
  decline.addEventListener('click', () => {
    if (decline.disabled) return;
    h.onRootDecline?.(command);
  });

  const pinField = el('div', { className: 'field deploycard-pin-field' });
  const pinInput = el('input') as HTMLInputElement;
  pinInput.type = 'text';
  pinInput.autocomplete = 'off';
  // Digits only, as on the deploy card: the deploy key's PIN is digits.
  pinInput.setAttribute('inputmode', 'numeric');
  pinInput.setAttribute('pattern', '[0-9]*');
  pinInput.placeholder = 'PIN';
  pinInput.setAttribute('data-root-pin', '');
  pinInput.setAttribute('aria-label', 'Deploy PIN');
  pinInput.disabled = true;
  pinField.appendChild(pinInput);

  const errorLine = el('div', { className: 'deploycard-pin-error' }, SENTENCE.wrongPin);
  errorLine.setAttribute('data-root-pin-error', '');
  errorLine.setAttribute('role', 'status');
  errorLine.hidden = true;

  const verifyingLine = el('div', { className: 'deploycard-verifying' }, SENTENCE.checking);
  verifyingLine.setAttribute('data-root-verifying', '');
  verifyingLine.setAttribute('role', 'status');
  verifyingLine.hidden = true;

  const submit = el('button', { className: 'btn btn--accent btn--wide' }, SENTENCE.submit) as HTMLButtonElement;
  submit.setAttribute('data-root-submit', '');
  submit.disabled = true;

  pinInput.addEventListener('input', () => {
    const digits = pinInput.value.replace(/[^0-9]/g, '');
    if (digits !== pinInput.value) pinInput.value = digits;
    refreshControls(section);
  });
  submit.addEventListener('click', () => {
    if (submit.disabled) return;
    h.onRootApprove?.(command, pinInput.value);
  });

  // Slid, not tapped, for the reason the deploy card gives: this runs a
  // command as root, and the slide's friction and the PIN after it are both
  // wanted for exactly that.
  const slider = slideToConfirm({
    label: SENTENCE.slide,
    caption: SENTENCE.caption,
    className: 'slider--deploy',
    onConfirm: () => {
      section.setAttribute('data-armed', 'true');
      refreshControls(section);
      pinInput.focus();
    },
  });
  slider.setAttribute('data-root-slide', '');

  const noKeyLine = el('div', { className: 'deploycard-pin-error' }, SENTENCE.noKey);
  noKeyLine.setAttribute('data-root-no-key', '');
  noKeyLine.setAttribute('role', 'status');
  noKeyLine.hidden = true;

  section.append(decline, slider, pinField, errorLine, noKeyLine, verifyingLine, submit);
  return section;
}

function refreshControls(section: HTMLElement): void {
  const armed = section.getAttribute('data-armed') === 'true';
  const verifying = section.getAttribute('data-verifying') === 'true'
    || section.getAttribute('data-in-flight') === 'true';
  const pinInput = section.querySelector('[data-root-pin]') as HTMLInputElement;
  const submit = section.querySelector('[data-root-submit]') as HTMLButtonElement;
  const decline = section.querySelector('[data-root-decline]') as HTMLButtonElement;
  pinInput.disabled = !armed || verifying;
  submit.disabled = !armed || verifying || pinInput.value.length === 0;
  decline.disabled = verifying;
}

/** The facts that change without changing the card: the title once the
 *  session's name is known, a PIN being checked, a wrong PIN. Applied to a
 *  new node and a reused one alike. */
function applyContext(wrap: HTMLElement, view: RootOverlayView): void {
  const title = wrap.querySelector('[data-root-title]');
  if (title) title.textContent = rootTitle(view.sessionName);
  const section = wrap.querySelector('[data-root-approve-section]') as HTMLElement | null;
  if (!section) return;
  section.setAttribute('data-verifying', String(Boolean(view.verifying)));
  section.setAttribute('data-in-flight', String(Boolean(view.inFlight)));
  (section.querySelector('[data-root-verifying]') as HTMLElement).hidden = !view.verifying;
  (section.querySelector('[data-root-pin-error]') as HTMLElement).hidden = !view.pinError;
  (section.querySelector('[data-root-no-key]') as HTMLElement).hidden = !view.noKey;
  refreshControls(section);
}

/** A card is the same card while its request, its command, its folder, its
 *  not-sent mark and whether this device's approval is out are. Any other
 *  change rebuilds it and disarms the slide and the PIN: a node kept across a change of command would show one command
 *  and approve another. A refusal by `tunneld` rebuilds it too, so the
 *  operator slides again rather than resubmitting an armed control. */
function cardKey(card: RootCard, notSent: string | null | undefined, approvalSent: boolean): string {
  return JSON.stringify([card.request_id, card.argv, card.cwd, notSent ?? '', approvalSent]);
}

/** This device's approval is out and the updater has said nothing yet: a
 *  grey line with no × and no control, in place of the slide, the PIN and
 *  Decline, so the card no longer reads as waiting for them. The deploy
 *  card's `checkingLine` is the same shape at the same moment; the words are
 *  this card's own, and the updater's `running` result replaces the line. */
function checkingLine(): HTMLElement {
  const banner = el('div', { className: 'statusbanner is-pending' });
  banner.setAttribute('data-root-checking', '');
  banner.setAttribute('role', 'status');
  banner.appendChild(el('div', { className: 's-main' }, SENTENCE.checking));
  return banner;
}

/** The card, or `previous` itself when it already shows this card. */
export function renderRootCard(card: RootCard, view: RootOverlayView, h: Handlers, previous: HTMLElement | null): HTMLElement {
  const key = cardKey(card, view.notSent, Boolean(view.approvalSent));
  if (previous && previous.getAttribute('data-root-key') === key) {
    applyContext(previous, view);
    return previous;
  }
  const wrap = el('div', { className: 'deploycard rootcard' });
  wrap.setAttribute('data-root-card', card.request_id);
  wrap.setAttribute('data-root-key', key);
  wrap.setAttribute('role', 'region');
  wrap.setAttribute('aria-label', 'Root command approval');

  const title = el('div', { className: 'rootcard-title' }, rootTitle(view.sessionName));
  title.setAttribute('data-root-title', '');
  wrap.appendChild(title);

  const command = el('code', { className: 'rootcard-command' }, commandLine(card.argv));
  command.setAttribute('data-root-command', '');
  wrap.appendChild(command);

  const folder = el('div', { className: 'rootcard-cwd' }, folderLine(card.cwd));
  folder.setAttribute('data-root-cwd', '');
  wrap.appendChild(folder);

  const fine = el('p', { className: 'deploycard-fine' }, SENTENCE.consequence);
  fine.setAttribute('data-root-consequence', '');
  wrap.appendChild(fine);

  if (view.notSent) {
    const line = el('div', { className: 'statusbanner is-halt' });
    line.setAttribute('data-root-not-sent', '');
    line.setAttribute('role', 'status');
    line.appendChild(el('div', { className: 's-main' }, ROOT_NOT_SENT));
    const kept = dismissible(line, `root-not-sent:${view.notSent}`);
    if (kept) wrap.appendChild(kept);
  }

  wrap.appendChild(view.approvalSent ? checkingLine() : approveSection(card, h));
  applyContext(wrap, view);
  return wrap;
}

/** Fills the landing's root slot: the card, the result that replaced it, or
 *  nothing. The card node is left in place when it is reused, so a focused
 *  PIN field keeps its focus. */
export function renderRootSlot(slot: HTMLElement, view: RootOverlayView | undefined, h: Handlers): void {
  const previous = slot.querySelector('[data-root-card]') as HTMLElement | null;
  if (view?.result) {
    // A result line is rebuilt each time; it holds nothing typed. Its × is
    // remembered by key, so a redraw after a dismissal draws nothing.
    const line = renderRootResult(view.result, h);
    slot.replaceChildren(...(line ? [line] : []));
    return;
  }
  if (!view?.card) { slot.replaceChildren(); return; }
  const node = renderRootCard(view.card, view, h, previous);
  if (node === previous) return;
  slot.replaceChildren(node);
}

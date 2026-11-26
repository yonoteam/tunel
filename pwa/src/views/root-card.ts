/**
 * Root commands require the deploy approval's slide and PIN. Declining takes
 * one tap. Reuse the card node across activity-map redraws to preserve typed
 * PIN digits, the armed slider and the iOS keyboard.
 *
 * Render each argument through `displaySafe` to distinguish spaces, empty
 * arguments and hidden or reversed text. Sign the raw `argv` and `cwd`,
 * not the escaped display text.
 */

import { dismissible, el } from './parts.js';
import { slideToConfirm } from './slider.js';
import type { Handlers } from './types.js';
import { commandLine, folderLine, rootResultSentence, rootResultTone, ROOT_NOT_SENT } from '../model/root.js';
import { rootCommandOf, type RootCard, type RootResult } from '../model/root.js';

/** The optional `sessionName` identifies the asking resident from the activity map. */
export interface RootOverlayView {
  card: RootCard | null;
  result?: RootResult;
  verifying?: boolean;
  pinError?: boolean;
  /** An approval found no deploy key on this device. */
  noKey?: boolean;
  notSent?: string | null;
  /** A sent answer remains unacknowledged. */
  inFlight?: boolean;
  /** Replace approval controls with pending status until the updater answers. */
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
  // Keep missing-key wording consistent with Settings.
  noKey: 'No deploy key on this device.',
  checking: 'Checking the PIN…',
};

export function rootTitle(sessionName?: string): string {
  return sessionName ? `${sessionName} asks to run as root` : 'A session asks to run as root';
}

/** Only red results are dismissible, consistent with other cards. Return null
 *  after dismissal. */
export function renderRootResult(r: RootResult, h?: Handlers): HTMLElement | null {
  const tone = rootResultTone(r);
  const banner = el('div', { className: `statusbanner ${tone}` });
  banner.setAttribute('data-root-result', r.outcome);
  banner.setAttribute('data-root-request', r.request_id);
  banner.setAttribute('role', 'status');
  banner.appendChild(el('div', { className: 's-main' }, rootResultSentence(r)));
  if (tone !== 'is-halt') return banner;
  const kept = dismissible(banner, `root:${r.request_id}:${r.outcome}`);
  // The dismiss helper hides it for this page. The handler persists dismissal.
  kept?.querySelector('[data-dismiss]')?.addEventListener('click', () => h?.onRootResultDismissed?.(r.request_id));
  return kept;
}

function approveSection(card: RootCard, h: Handlers): HTMLElement {
  // Sign the command snapshot displayed on this card, not a newer model value.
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
  // Match the deploy key's numeric PIN policy.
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

  // Require a deliberate slide and PIN because approval runs a command as root.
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

/** Update session name and verification state without resetting PIN entry. */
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

/** Rebuild the card and disarm its slide and PIN when the request id, arguments,
 *  folder, not-sent mark or this device's approval-sent state changes. Reusing
 *  controls across command changes could approve a different command.
 *  A `tunneld` refusal also requires a new slide before resubmission. */
function cardKey(card: RootCard, notSent: string | null | undefined, approvalSent: boolean): string {
  return JSON.stringify([card.request_id, card.argv, card.cwd, notSent ?? '', approvalSent]);
}

/** After approval, replace the slider, PIN and Decline with pending status
 *  until the updater's `running` result arrives, as on the deploy card. */
function checkingLine(): HTMLElement {
  const banner = el('div', { className: 'statusbanner is-pending' });
  banner.setAttribute('data-root-checking', '');
  banner.setAttribute('role', 'status');
  banner.appendChild(el('div', { className: 's-main' }, SENTENCE.checking));
  return banner;
}

/** The root card renderer preserves the previous node's identity while its card key is unchanged. */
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

/** The root slot renderer leaves a reused card attached so its PIN field retains focus. */
export function renderRootSlot(slot: HTMLElement, view: RootOverlayView | undefined, h: Handlers): void {
  const previous = slot.querySelector('[data-root-card]') as HTMLElement | null;
  if (view?.result) {
    // Results hold no input state. Keyed dismissal persists across redraws.
    const line = renderRootResult(view.result, h);
    slot.replaceChildren(...(line ? [line] : []));
    return;
  }
  if (!view?.card) { slot.replaceChildren(); return; }
  const node = renderRootCard(view.card, view, h, previous);
  if (node === previous) return;
  slot.replaceChildren(node);
}

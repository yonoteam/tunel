/**
 * Deploy approval installs software as root and can replace the PWA code that
 * holds this phone's keys. Approval follows these constraints:
 *
 * - Keep the card above the session rows so affected sessions remain visible.
 * - Require a slide followed by a PIN, unlike ordinary approval cards.
 * - Accept digits only, stripping other input instead of blocking keystrokes.
 *   Short PINs rely on the Argon2id cost in `wrapDeployKey` for protection
 *   against offline guessing of a stolen wrapped key.
 * - Use the existing session list instead of duplicating running residents
 *   inside the card, where a second list could become stale.
 *
 * Reuse the previous card node when its identity is unchanged. Activity-map
 * redraws must preserve typed PIN digits and the iOS keyboard, as well as the
 * slide's armed state. An opened disclosure is kept by its own key, so it
 * also survives a rebuilt card.
 */

import { dismissible, el, clockTime, pinInputEl, unfold, withToneIcon } from './parts.js';
import { fileSize } from './files.js';
import { EXPLAIN_LEAD } from '../model/trace-words.js';
import { setSlideAvailable, slideToConfirm } from './slider.js';
import type { Handlers } from './types.js';
import type { DeployTarget } from '../frame-body.js';

/** The view projection is separate from the wire type so either can change
 *  independently. */
export interface DeployCardView {
  request_id: string;
  bundle_sha256: string;
  serial: number;
  targets: DeployTarget[];
  staged_at: number;
  expires_at: number;
  provenance: string;
  /** Unverified stager claims, passed through from `parseDeployCard`. */
  claimed_commit?: string;
  claimed_summary?: string;
  /** Omitted by older updaters. The consequence line must then report that
   *  automatic rollback is unavailable. */
  watchdog?: boolean;
  /** An earlier failed rollback without a subsequent confirmed install.
   *  Display its warning first. */
  previous_rollback_failed?: boolean;
}

/** Results can follow approval by this device or another device. */
export interface DeployResultView {
  request_id: string;
  serial: number;
  outcome: string;
  message: string;
  candidate_build?: string;
  /** One closed word naming the cause, passed through from the updater as
   *  open text. A word this build has no sentence for reads as no word. */
  reason?: string;
  /** Stored separately by the updater and included on every result until a
   *  confirmed install resolves the failed rollback. */
  outstanding_rollback_failure?: boolean;
}

/** The updater's commit window (`COMMIT_WINDOW` in
 *  `crates/tunel-updated/src/watchdog.rs`), in the minutes both sentences
 *  that name it use. */
export const COMMIT_WINDOW_MINUTES = 5;

/** The sentence after "Not installed." for each closed word a `refused`
 *  result carries (`proto::update::deploy_reason::REFUSED`). */
export const DEPLOY_REFUSED_SENTENCE: Readonly<Record<string, string>> = {
  no_updater: 'Deploys are not set up on this computer.',
  expired: 'The approval came too late.',
  already_used: 'This deploy was already approved.',
  not_waiting: 'This deploy is no longer waiting.',
  key_not_trusted: 'This device’s deploy key is not trusted.',
  invalid: 'The approval could not be checked.',
  mismatch: 'The approval does not match this deploy.',
  internal: 'Something went wrong on the computer.',
  root_running: 'A root command is running.',
  previous_pending: 'The previous deploy is still being checked. Approve this one after its result appears.',
  not_copied: 'The running version could not be saved.',
  record_unsaved: 'The install record could not be saved.',
  not_unpacked: 'The deploy could not be unpacked.',
};

/** The cause line beneath a `rolled_back` or `rollback_failed` sentence for
 *  each closed word (`proto::update::deploy_reason::ROLLBACK`).
 *  `install_failed` is the catch-all every older updater sends. */
export const DEPLOY_ROLLBACK_CAUSE: Readonly<Record<string, string>> = {
  no_device_reached: `No device opened the new version within ${COMMIT_WINDOW_MINUTES} minutes.`,
  install_failed: 'The deploy did not finish installing.',
  files_not_written: 'The new version could not be installed.',
  restart_failed: 'Tunel did not restart in time.',
  install_interrupted: 'The install stopped before it finished.',
  record_unsaved: 'The install record could not be saved.',
  record_unreadable: 'The install record could not be read.',
};

/** The table's entry for `word`, never an inherited property such as
 *  `constructor`. */
function lookup(table: Readonly<Record<string, string>>, word: string | undefined): string | undefined {
  return word !== undefined && Object.prototype.hasOwnProperty.call(table, word) ? table[word] : undefined;
}

export interface DeployContext {
  result?: DeployResultView;
  /** The verifying flag shows progress while Argon2id unwraps the key so the phone does not appear
   *  frozen. See `DEPLOY_ARGON2_OPTS` for the measured cost. */
  verifying?: boolean;
  /** Local key-unwrapping failure. No approval has been sent to the server. */
  pinError?: boolean;
  /** After local approval with watchdog support, replace approval controls
   *  with the pending checking line until a result arrives. */
  checking?: boolean;
  /** This device sent a decline and waits for the card to be withdrawn. */
  declining?: boolean;
  /** This device's PIN was accepted and its approval sent. */
  approved?: boolean;
  now: number;
  /** Pass the previous card node to preserve PIN entry and expanded details.
   *  Use `null` on first render or when changing cards. */
  previous: HTMLElement | null;
}

/** Omit the overlay when no build is staged. */
export interface DeployOverlayView {
  card: DeployCardView;
  result?: DeployResultView;
  verifying?: boolean;
  pinError?: boolean;
  checking?: boolean;
  declining?: boolean;
  approved?: boolean;
}

const SENTENCE = {
  checking: 'Checking the new version…',
  installed: 'Deploy installed.',
  rolledBack: 'Deploy rolled back. The previous version is restored.',
  rollbackFailed: 'Rollback failed. The previous version could not be restored.',
  lastRollbackFailed: 'The last rollback failed.',
  refused: 'Not installed.',
  failed: 'Deploy failed.',
  noSummary: 'No summary was given.',
  withWatchdog: `Restarts Tunel. Rolls back if no device opens the new version within ${COMMIT_WINDOW_MINUTES} minutes.`,
  withoutWatchdog: 'Restarts Tunel. No automatic rollback on this computer.',
  slide: 'Slide to approve',
  caption: 'Then enter the deploy PIN.',
  submit: 'Confirm PIN and install',
  decline: 'Slide to decline',
};

/** The updater's free text is
 *  never part of this line. */
function resultSentence(r: DeployResultView): string {
  switch (r.outcome) {
    case 'awaiting_commit': return SENTENCE.checking;
    case 'installed': return SENTENCE.installed;
    case 'rollback_failed': return SENTENCE.rollbackFailed;
    case 'rolled_back': return SENTENCE.rolledBack;
    case 'refused': {
      const why = lookup(DEPLOY_REFUSED_SENTENCE, r.reason);
      return why ? `${SENTENCE.refused} ${why}` : SENTENCE.refused;
    }
    default: return SENTENCE.failed;
  }
}

/** The cause line beneath a rollback sentence, from its word only. */
function rollbackCause(r: DeployResultView): string | undefined {
  if (r.outcome !== 'rolled_back' && r.outcome !== 'rollback_failed') return undefined;
  return lookup(DEPLOY_ROLLBACK_CAUSE, r.reason);
}

/** The first line of the explanation behind a result's disclosure, written
 *  for the resident the operator may paste it to. Outcomes with no lead
 *  (`installed`, `awaiting_commit`) draw no disclosure: their sentence is the
 *  whole account. */
function resultLead(outcome: string): string | undefined {
  switch (outcome) {
    case 'awaiting_commit': case 'installed': return undefined;
    case 'refused': return EXPLAIN_LEAD['deploy-refused'];
    case 'rolled_back': return EXPLAIN_LEAD['deploy-rolled-back'];
    case 'rollback_failed': return EXPLAIN_LEAD['deploy-rollback-failed'];
    default: return EXPLAIN_LEAD['deploy-unknown-outcome'];
  }
}

/** A refusal changes nothing and `awaiting_commit` is unresolved, so both use
 *  pending styling. Only `installed` is success. Other outcomes leave the
 *  server outside the requested state and use halt styling. */
function outcomeClass(outcome: string): string {
  if (outcome === 'installed') return 'is-ok';
  if (outcome === 'refused' || outcome === 'awaiting_commit') return 'is-pending';
  return 'is-halt';
}

/** The operator requires this warning to remain until a later install is
 *  confirmed. Do not add a dismissal control. */
function rollbackWarning(text: string = SENTENCE.rollbackFailed): HTMLElement {
  const line = el('div', { className: 'statusbanner is-halt' }, text);
  withToneIcon(line);
  line.setAttribute('data-deploy-rollback-warning', '');
  line.setAttribute('role', 'status');
  return line;
}

/** A `rollback_failed` result supplies the persistent warning itself. Avoid
 *  duplicate warnings. Other red outcomes are dismissible per deploy and
 *  outcome. Grey and green outcomes have no dismissal control. */
function resultLines(r: DeployResultView, cardLeadsWithWarning = false): HTMLElement[] {
  const lines: HTMLElement[] = [];
  const banner = el('div', { className: `statusbanner ${outcomeClass(r.outcome)}` });
  withToneIcon(banner);
  banner.setAttribute('data-deploy-result', r.outcome);
  banner.setAttribute('role', 'status');
  const main = el('div', { className: 's-main' });
  // The cause sits below the fixed outcome sentence so the operator can
  // assess each rollback separately.
  const cause = rollbackCause(r);
  let message: string | Node = resultSentence(r);
  if (cause) {
    const said = document.createDocumentFragment();
    const line = el('div', { className: 'deploycard-cause' }, cause);
    line.setAttribute('data-deploy-cause', '');
    said.append(message, line);
    message = said;
  }
  // The updater's own text is never on the main line. It sits behind the
  // disclosure, with the outcome and word, for the resident to read.
  const lead = resultLead(r.outcome);
  if (r.message && lead !== undefined) {
    main.appendChild(unfold({
      key: `deploy-result:${r.request_id}:${r.serial}:${r.outcome}`, message, lead,
      detail: `outcome: ${r.outcome}\nreason: ${r.reason || 'none'}\nmessage: ${r.message}`,
    }));
  } else {
    main.append(message);
  }
  banner.appendChild(main);
  const red = outcomeClass(r.outcome) === 'is-halt' && r.outcome !== 'rollback_failed';
  if (!red || dismissible(banner, `deploy:${r.request_id}:${r.serial}:${r.outcome}`)) lines.push(banner);
  if (r.outstanding_rollback_failure && r.outcome !== 'rollback_failed' && !cardLeadsWithWarning) {
    lines.push(rollbackWarning());
  }
  return lines;
}

/** After local approval, show the same pending line as `awaiting_commit`
 *  instead of continuing to offer the slider. */
function checkingLine(): HTMLElement {
  const banner = el('div', { className: 'statusbanner is-pending' });
  withToneIcon(banner);
  banner.setAttribute('data-deploy-checking', '');
  banner.setAttribute('role', 'status');
  banner.appendChild(el('div', { className: 's-main' }, SENTENCE.checking));
  return banner;
}

/** Results can arrive without a card, including after a late device connection.
 *  Return null when dismissal leaves no lines to display. */
export function renderDeployStatus(r: DeployResultView): HTMLElement | null {
  const lines = resultLines(r);
  if (lines.length === 0) return null;
  const wrap = el('div', { className: 'deploystatus' });
  wrap.setAttribute('data-deploy-status', r.request_id);
  wrap.append(...lines);
  return wrap;
}

/** Whole seconds are sufficient for judging whether time remains to read the card. */
function expiresText(expiresAt: number, now: number): string {
  const ms = expiresAt - now;
  if (ms <= 0) return 'Expired.';
  const totalSec = Math.floor(ms / 1000);
  const mins = Math.floor(totalSec / 60);
  const secs = totalSec % 60;
  return `Expires in ${mins > 0 ? `${mins}m ${String(secs).padStart(2, '0')}s` : `${secs}s`}`;
}

/** The card key includes the request id so cancelling and restaging at the same serial
 *  creates a new card. Outcome changes also require a new card.
 *
 *  Keep `deployCardKey` private. The list checks the returned node's identity for
 *  reuse rather than duplicating this logic. Disagreement would leave a fresh
 *  node unattached and the stale original displayed, which could still pass
 *  value and focus assertions on that original. */
function deployCardKey(card: DeployCardView, result?: DeployResultView, checking?: boolean): string {
  return [
    !result && checking ? 'checking' : '',
    card.request_id, card.serial, result?.outcome ?? '', result?.message ?? '', result?.reason ?? '',
    result?.outstanding_rollback_failure ? 'w' : '', card.watchdog ? 'd' : '',
    card.previous_rollback_failed ? 'f' : '',
  ].join(':');
}

/** A right arrow, the PIN box's confirm glyph. */
function arrowIcon(): SVGElement {
  const ns = 'http://www.w3.org/2000/svg';
  const svg = document.createElementNS(ns, 'svg');
  svg.setAttribute('class', 'i');
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('aria-hidden', 'true');
  const path = document.createElementNS(ns, 'path');
  path.setAttribute('d', 'M5 12h13M13 6l6 6-6 6');
  svg.appendChild(path);
  return svg;
}

/** The PIN box that replaces the approve slider once it is slid: a numeric
 *  field with its confirm arrow inside. Shared by the deploy and root cards.
 *  The arrow keeps the confirm action's full name for assistive technology. */
export function pinBox(o: { pinMarker: string; goMarker: string; goLabel: string }): {
  field: HTMLElement; input: HTMLInputElement; go: HTMLButtonElement;
} {
  const field = el('div', { className: 'field deploycard-pin-field pin-box' });
  // Keyboard hints do not constrain paste, autofill or physical keyboards.
  // The input listener also strips non-digits to enforce the numeric PIN rule.
  const input = pinInputEl();
  input.placeholder = 'PIN';
  input.setAttribute(o.pinMarker, '');
  input.setAttribute('aria-label', 'Deploy PIN');
  input.disabled = true;
  const go = el('button', { className: 'pin-go' }) as HTMLButtonElement;
  go.type = 'button';
  go.setAttribute(o.goMarker, '');
  go.setAttribute('aria-label', o.goLabel);
  go.title = o.goLabel;
  go.appendChild(arrowIcon());
  go.disabled = true;
  input.addEventListener('input', () => {
    const digits = input.value.replace(/[^0-9]/g, '');
    if (digits !== input.value) input.value = digits;
  });
  input.addEventListener('keydown', (e) => {
    if ((e as KeyboardEvent).key !== 'Enter') return;
    e.preventDefault();
    go.click();
  });
  field.append(input, go);
  field.hidden = true;
  return { field, input, go };
}

/** The red decline slider below the approve controls. A slide, not a tap,
 *  so a declined card is never the result of a stray touch. */
export function declineSlider(label: string, marker: string, onConfirm: () => void): HTMLElement {
  const slider = slideToConfirm({ label, className: 'slider--halt approval-decline', onConfirm });
  slider.setAttribute(marker, '');
  return slider;
}

/** Shared interaction only; each card decides availability from its own state. */
export function approvalControls(o: {
  approveLabel: string; caption?: string; slideClass: string;
  pinLabel: string; declineLabel: string;
  onArmed: () => void; onPinSubmit: (pin: string) => void; onDecline?: () => void;
  attrs: { slide: string; pin: string; submit: string; decline: string };
}): {
  slider: HTMLElement; pinField: HTMLElement; pinInput: HTMLInputElement; decline: HTMLElement | null;
  refresh(state: {
    armed: boolean; approveMovable: boolean; pinEnabled: boolean; submitEnabled: boolean;
    declineVisible: boolean; declineMovable: boolean;
  }): void;
} {
  const { field: pinField, input: pinInput, go: submit } = pinBox({
    pinMarker: o.attrs.pin, goMarker: o.attrs.submit, goLabel: o.pinLabel,
  });
  submit.addEventListener('click', () => {
    if (submit.disabled) return;
    o.onPinSubmit(pinInput.value);
  });
  const slider = slideToConfirm({
    label: o.approveLabel, caption: o.caption, className: o.slideClass,
    onConfirm: () => {
      o.onArmed();
      pinInput.focus();
    },
  });
  slider.setAttribute(o.attrs.slide, '');
  const decline = o.onDecline
    ? declineSlider(o.declineLabel, o.attrs.decline, o.onDecline)
    : null;
  return {
    slider, pinField, pinInput, decline,
    refresh(state) {
      slider.hidden = state.armed;
      pinField.hidden = !state.armed;
      setSlideAvailable(slider, state.approveMovable);
      pinInput.disabled = !state.pinEnabled;
      submit.disabled = !state.submitEnabled;
      if (decline) {
        decline.hidden = !state.declineVisible;
        setSlideAvailable(decline, state.declineMovable);
      }
    },
  };
}

type ApproveSection = HTMLElement & { refreshControls(): void };

/** Build once per card to preserve the slider and PIN entry across redraws.
 *  Approve slider, then the red decline slider; once the approve slide
 *  completes, the PIN box takes the approve slider's place and decline
 *  remains below until the PIN is accepted. */
function approveSection(card: DeployCardView, h: Handlers): HTMLElement {
  const section = el('div', { className: 'deploycard-approve' }) as ApproveSection;
  section.setAttribute('data-deploy-approve-section', '');

  // Deploy approval installs as root and can replace the code holding keys.
  const onDecline = h.onDeployDecline;
  const controls = approvalControls({
    approveLabel: SENTENCE.slide, caption: SENTENCE.caption, slideClass: 'slider--deploy',
    pinLabel: SENTENCE.submit, declineLabel: SENTENCE.decline,
    onArmed: () => {
      section.setAttribute('data-armed', 'true');
      section.refreshControls();
    },
    onPinSubmit: (pin) => h.onDeployApprove?.(card.request_id, pin),
    onDecline: onDecline ? () => onDecline(card.request_id) : undefined,
    attrs: { slide: 'data-deploy-slide', pin: 'data-deploy-pin', submit: 'data-deploy-submit', decline: 'data-deploy-decline' },
  });
  const { slider, pinField, pinInput, decline } = controls;
  section.refreshControls = () => refreshDeployControls(section, controls);

  const errorLine = el('div', { className: 'field-error' }, 'Wrong PIN. Try again.');
  errorLine.setAttribute('data-deploy-pin-error', '');
  errorLine.setAttribute('role', 'status');
  errorLine.hidden = true;

  const verifyingLine = el('div', { className: 'deploycard-verifying' }, 'Checking the PIN…');
  verifyingLine.setAttribute('data-deploy-verifying', '');
  verifyingLine.setAttribute('role', 'status');
  verifyingLine.hidden = true;

  pinInput.addEventListener('input', () => section.refreshControls());

  section.append(slider, pinField, errorLine, verifyingLine);
  if (decline) section.appendChild(decline);
  section.refreshControls();
  return section;
}

/** One place decides what the approve section shows and allows, from the
 *  attributes `applyContext` keeps current. */
function refreshDeployControls(section: HTMLElement, controls: ReturnType<typeof approvalControls>): void {
  const armed = section.getAttribute('data-armed') === 'true';
  const verifying = section.getAttribute('data-verifying') === 'true';
  const declining = section.getAttribute('data-declining') === 'true';
  const approved = section.getAttribute('data-approved') === 'true';
  controls.refresh({
    armed, approveMovable: !declining,
    pinEnabled: armed && !verifying && !declining,
    submitEnabled: armed && !verifying && !declining && controls.pinInput.value.length > 0,
    declineVisible: !approved, declineMovable: !verifying && !declining,
  });
}

/** Update verification state without replacing the slider or PIN input. */
function applyContext(wrap: HTMLElement, ctx: DeployContext): void {
  const section = wrap.querySelector('[data-deploy-approve-section]') as ApproveSection | null;
  if (!section) return; // Results replace the approval section.
  const errorLine = section.querySelector('[data-deploy-pin-error]') as HTMLElement;
  const verifyingLine = section.querySelector('[data-deploy-verifying]') as HTMLElement;

  section.setAttribute('data-verifying', String(Boolean(ctx.verifying)));
  section.setAttribute('data-declining', String(Boolean(ctx.declining)));
  section.setAttribute('data-approved', String(Boolean(ctx.approved)));
  verifyingLine.hidden = !ctx.verifying;
  errorLine.hidden = !ctx.pinError;
  section.refreshControls();
}

/** The inventory line counts install targets rather than describing them as individual files. */
function inventoryLine(targets: DeployTarget[]): string {
  const total = targets.reduce((sum, t) => sum + t.bytes, 0);
  return `${targets.length} ${targets.length === 1 ? 'target' : 'targets'} · ${fileSize(total)}`;
}

/** The updater-measured facts and the stager's unverified claims, as text
 *  behind the summary line's disclosure: the full hash for comparison with
 *  the computer's logs, each target, the total, the serial, the claimed
 *  commit, the staging time and the unverified origin hint. */
function factsText(card: DeployCardView): string {
  return [
    `Bundle ${card.bundle_sha256}`,
    ...card.targets.map((t) => `${t.name} ${fileSize(t.bytes)}`),
    `Total ${inventoryLine(card.targets)}`,
    `Serial ${card.serial}`,
    ...(card.claimed_commit ? [card.claimed_commit] : []),
    `Staged ${clockTime(card.staged_at)}`,
    `Staging origin (unverified hint): ${card.provenance}`,
  ].join('\n');
}

/** The summary line carries the card's one disclosure.
 *  Keyed by request and serial so the facts
 *  stay open across redraws and a rebuilt card while the card stays. */
function claimedBlock(card: DeployCardView): HTMLElement {
  const block = el('div', { className: 'deploycard-claimed' });
  block.setAttribute('data-deploy-claimed', '');
  const summary = el('span', { className: 'deploycard-claimed-summary' }, card.claimed_summary || SENTENCE.noSummary);
  if (card.claimed_summary) summary.setAttribute('data-deploy-claimed-summary', '');
  const facts = unfold({ key: `deploy-facts:${card.request_id}:${card.serial}`, message: summary, detail: factsText(card) });
  facts.setAttribute('data-deploy-details', '');
  block.appendChild(facts);
  return block;
}

/** The deploy card keeps updater-measured bundle facts distinct from unverified stager claims.
 *  A result replaces approval controls because the decision is complete. */
export function renderDeployCard(card: DeployCardView, h: Handlers, ctx: DeployContext): HTMLElement {
  const key = deployCardKey(card, ctx.result, ctx.checking);
  if (ctx.previous && ctx.previous.getAttribute('data-deploy-key') === key) {
    const exp = ctx.previous.querySelector('[data-deploy-expires]');
    if (exp) exp.textContent = expiresText(card.expires_at, ctx.now);
    applyContext(ctx.previous, ctx);
    return ctx.previous;
  }

  const wrap = el('div', { className: 'deploycard' });
  wrap.setAttribute('data-deploy-request', card.request_id);
  wrap.setAttribute('data-deploy-serial', String(card.serial));
  wrap.setAttribute('data-deploy-key', key);
  wrap.setAttribute('role', 'region');
  wrap.setAttribute('aria-label', 'Deploy approval');

  // A current rollback-failure result supplies the warning, without a duplicate.
  const leadsWithWarning = Boolean(card.previous_rollback_failed) && ctx.result?.outcome !== 'rollback_failed';
  if (leadsWithWarning) wrap.appendChild(rollbackWarning(SENTENCE.lastRollbackFailed));

  const head = el('div', { className: 'deploycard-head' });
  head.appendChild(el('span', { className: 'eyebrow' }, 'Deploy staged'));
  const exp = el('span', { className: 'deploycard-expires' }, expiresText(card.expires_at, ctx.now));
  exp.setAttribute('data-deploy-expires', '');
  head.appendChild(exp);
  wrap.appendChild(head);

  wrap.appendChild(claimedBlock(card));

  const consequence = el('p', { className: 'deploycard-fine' },
    card.watchdog ? SENTENCE.withWatchdog : SENTENCE.withoutWatchdog);
  consequence.setAttribute('data-deploy-consequence', '');
  wrap.appendChild(consequence);

  if (ctx.result) {
    wrap.append(...resultLines(ctx.result, leadsWithWarning));
  } else if (ctx.checking) {
    wrap.appendChild(checkingLine());
  } else {
    wrap.appendChild(approveSection(card, h));
    applyContext(wrap, ctx);
  }

  return wrap;
}

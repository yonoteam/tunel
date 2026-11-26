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
 * slide's armed state and expanded technical details.
 */

import { dismissible, el, clockTime } from './parts.js';
import { fileSize } from './files.js';
import { slideToConfirm } from './slider.js';
import type { Handlers } from './types.js';
import type { DeployTarget } from '../frame-body.js';

/** The view projection is separate from the wire type so either can change
 *  independently. */
export interface DeployCardView {
  request_id: string;
  bundle_sha256: string;
  short_hash: string;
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
  /** Open text, passed through from the updater. */
  reason?: string;
  /** Stored separately by the updater and included on every result until a
   *  confirmed install resolves the failed rollback. */
  outstanding_rollback_failure?: boolean;
}

export const REASON_NO_DEVICE_REACHED = 'no_device_reached';
export const REASON_INSTALL_FAILED = 'install_failed';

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
}

const SENTENCE = {
  checking: 'Checking the new build…',
  installed: 'Update installed.',
  rolledBack: 'Update rolled back. The previous build is restored.',
  rollbackFailed: 'Rollback failed. The previous build could not be restored.',
  lastRollbackFailed: 'The last rollback failed.',
  refused: 'Refused.',
  withWatchdog: 'Restarts Tunel. If no device reconnects to the new build within 5 minutes, the previous build is restored.',
  withoutWatchdog: 'Restarts Tunel. No automatic rollback on this server.',
  slide: 'Slide to approve',
};

/** Display unknown outcomes as failures with the updater's message. */
function resultSentence(r: DeployResultView): string {
  switch (r.outcome) {
    case 'awaiting_commit': return SENTENCE.checking;
    case 'installed': return SENTENCE.installed;
    case 'rollback_failed': return SENTENCE.rollbackFailed;
    case 'rolled_back':
      return SENTENCE.rolledBack;
    case 'refused': return r.message ? `${SENTENCE.refused} ${r.message}` : SENTENCE.refused;
    default: return r.message ? `Failed (${r.outcome}). ${r.message}` : `Failed (${r.outcome}).`;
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
  banner.setAttribute('data-deploy-result', r.outcome);
  banner.setAttribute('role', 'status');
  const main = el('div', { className: 's-main' }, resultSentence(r));
  banner.appendChild(main);
  const red = outcomeClass(r.outcome) === 'is-halt' && r.outcome !== 'rollback_failed';
  if (!red || dismissible(banner, `deploy:${r.request_id}:${r.serial}:${r.outcome}`)) lines.push(banner);
  if (r.outstanding_rollback_failure && r.outcome !== 'rollback_failed' && !cardLeadsWithWarning) {
    lines.push(rollbackWarning());
  }
  // Keep the updater's cause below the fixed outcome sentence so the operator
  // can assess each rollback failure separately.
  if (r.message && (r.outcome === 'rolled_back' || r.outcome === 'rollback_failed')) {
    const cause = el('div', { className: 'deploycard-cause' }, r.message);
    cause.setAttribute('data-deploy-cause', '');
    main.appendChild(cause);
  }
  return lines;
}

/** After local approval, show the same pending line as `awaiting_commit`
 *  instead of continuing to offer the slider. */
function checkingLine(): HTMLElement {
  const banner = el('div', { className: 'statusbanner is-pending' });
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
function countdown(expiresAt: number, now: number): string {
  const ms = expiresAt - now;
  if (ms <= 0) return 'expired';
  const totalSec = Math.floor(ms / 1000);
  const mins = Math.floor(totalSec / 60);
  const secs = totalSec % 60;
  return mins > 0 ? `${mins}m ${String(secs).padStart(2, '0')}s` : `${secs}s`;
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

/** Build once per card to preserve the slider and PIN entry across redraws. */
function approveSection(card: DeployCardView, h: Handlers): HTMLElement {
  const section = el('div', { className: 'deploycard-approve' });
  section.setAttribute('data-deploy-approve-section', '');

  const pinField = el('div', { className: 'field deploycard-pin-field' });
  const pinInput = el('input') as HTMLInputElement;
  pinInput.type = 'text';
  pinInput.autocomplete = 'off';
  // Keyboard hints do not constrain paste, autofill or physical keyboards.
  // The input listener also strips non-digits to enforce the numeric PIN rule.
  pinInput.setAttribute('inputmode', 'numeric');
  pinInput.setAttribute('pattern', '[0-9]*');
  pinInput.placeholder = 'PIN';
  pinInput.setAttribute('data-deploy-pin', '');
  pinInput.setAttribute('aria-label', 'Deploy PIN');
  pinInput.disabled = true;
  pinField.appendChild(pinInput);

  const errorLine = el('div', { className: 'deploycard-pin-error' }, 'Wrong PIN. Try again.');
  errorLine.setAttribute('data-deploy-pin-error', '');
  errorLine.setAttribute('role', 'status');
  errorLine.hidden = true;

  const verifyingLine = el('div', { className: 'deploycard-verifying' }, 'Checking the PIN…');
  verifyingLine.setAttribute('data-deploy-verifying', '');
  verifyingLine.setAttribute('role', 'status');
  verifyingLine.hidden = true;

  const submit = el('button', { className: 'btn btn--accent btn--wide' }, 'Confirm PIN and install') as HTMLButtonElement;
  submit.setAttribute('data-deploy-submit', '');
  submit.disabled = true;

  const refresh = (): void => {
    const armed = section.getAttribute('data-armed') === 'true';
    const verifying = section.getAttribute('data-verifying') === 'true';
    pinInput.disabled = !armed || verifying;
    submit.disabled = !armed || verifying || pinInput.value.length === 0;
  };

  pinInput.addEventListener('input', () => {
    const digits = pinInput.value.replace(/[^0-9]/g, '');
    if (digits !== pinInput.value) pinInput.value = digits;
    refresh();
  });
  submit.addEventListener('click', () => {
    if (submit.disabled) return;
    h.onDeployApprove?.(card.request_id, pinInput.value);
  });

  // The operator requires slide-then-PIN approval because deploys install as
  // root and can replace the PWA code holding device keys. This intentionally
  // differs from ordinary approval cards' tap interaction.
  const slider = slideToConfirm({
    label: SENTENCE.slide,
    caption: 'Then enter the deploy PIN below',
    className: 'slider--deploy',
    onConfirm: () => {
      section.setAttribute('data-armed', 'true');
      refresh();
      pinInput.focus();
    },
  });
  slider.setAttribute('data-deploy-slide', '');

  section.append(slider, pinField, errorLine, verifyingLine, submit);
  return section;
}

/** Update verification state without replacing the slider or PIN input. */
function applyContext(wrap: HTMLElement, ctx: DeployContext): void {
  const section = wrap.querySelector('[data-deploy-approve-section]') as HTMLElement | null;
  if (!section) return; // Results replace the approval section.
  const pinInput = section.querySelector('[data-deploy-pin]') as HTMLInputElement;
  const submit = section.querySelector('[data-deploy-submit]') as HTMLButtonElement;
  const errorLine = section.querySelector('[data-deploy-pin-error]') as HTMLElement;
  const verifyingLine = section.querySelector('[data-deploy-verifying]') as HTMLElement;

  section.setAttribute('data-verifying', String(Boolean(ctx.verifying)));
  verifyingLine.hidden = !ctx.verifying;
  errorLine.hidden = !ctx.pinError;

  const armed = section.getAttribute('data-armed') === 'true';
  pinInput.disabled = !armed || Boolean(ctx.verifying);
  submit.disabled = !armed || Boolean(ctx.verifying) || pinInput.value.length === 0;
}

function targetsBlock(targets: DeployTarget[]): HTMLElement {
  const block = el('div', { className: 'deploycard-targets' });
  for (const t of targets) {
    const row = el('div', { className: 'deploycard-target' });
    row.setAttribute('data-deploy-target', t.name);
    row.appendChild(el('span', {}, t.name));
    row.appendChild(el('span', { className: 'deploycard-target-size' }, fileSize(t.bytes)));
    block.appendChild(row);
  }
  return block;
}

/** Explicitly report a missing summary instead of leaving an unexplained blank.
 *  Commit claims are displayed separately in technical details. */
function claimedBlock(card: DeployCardView): HTMLElement {
  const block = el('div', { className: 'deploycard-claimed' });
  block.setAttribute('data-deploy-claimed', '');
  if (card.claimed_summary) {
    const summary = el('div', { className: 'deploycard-claimed-summary' }, card.claimed_summary);
    summary.setAttribute('data-deploy-claimed-summary', '');
    block.appendChild(summary);
  }
  if (!card.claimed_summary) {
    block.appendChild(el('div', { className: 'deploycard-claimed-summary' }, 'The stager sent no commit or summary.'));
  }
  return block;
}

/** The inventory line counts install targets rather than describing them as individual files. */
function inventoryLine(targets: DeployTarget[]): string {
  const total = targets.reduce((sum, t) => sum + t.bytes, 0);
  return `${targets.length} ${targets.length === 1 ? 'target' : 'targets'} · ${fileSize(total)}`;
}

/** Reusing the card node preserves the native details element's expanded state. */
function detailsBlock(card: DeployCardView): HTMLElement {
  const details = el('details', { className: 'deploycard-details' });
  details.setAttribute('data-deploy-details', '');
  details.appendChild(el('summary', {}, 'Technical details'));

  const hashRow = el('div', { className: 'deploycard-row' });
  hashRow.appendChild(el('span', { className: 'deploycard-label' }, 'Bundle'));
  const hashVal = el('div', { className: 'deploycard-hash' });
  const short = el('span', { className: 'deploycard-hash-short' }, card.short_hash);
  short.setAttribute('data-deploy-hash-short', '');
  const full = el('div', { className: 'deploycard-hash-full' }, card.bundle_sha256);
  full.setAttribute('data-deploy-hash-full', '');
  hashVal.append(short, full);
  hashRow.appendChild(hashVal);
  details.appendChild(hashRow);

  details.appendChild(targetsBlock(card.targets));

  // Keep unverified commit provenance in technical details, after the summary.
  if (card.claimed_commit) {
    const commit = el('div', { className: 'deploycard-commit' }, card.claimed_commit);
    commit.setAttribute('data-deploy-claimed-commit', '');
    details.appendChild(commit);
  }

  const staged = el('div', { className: 'deploycard-row' });
  staged.appendChild(el('span', { className: 'deploycard-label' }, 'Staged'));
  const stagedAt = el('span', {}, clockTime(card.staged_at));
  stagedAt.setAttribute('data-deploy-staged', '');
  staged.appendChild(stagedAt);
  details.appendChild(staged);

  const provenance = el('div', { className: 'deploycard-provenance' },
    `Staging origin (unverified hint): ${card.provenance}`);
  provenance.setAttribute('data-deploy-provenance', '');
  details.appendChild(provenance);
  return details;
}

/** The deploy card keeps updater-measured bundle facts distinct from unverified stager claims.
 *  A result replaces approval controls because the decision is complete. */
export function renderDeployCard(card: DeployCardView, h: Handlers, ctx: DeployContext): HTMLElement {
  const key = deployCardKey(card, ctx.result, ctx.checking);
  if (ctx.previous && ctx.previous.getAttribute('data-deploy-key') === key) {
    const exp = ctx.previous.querySelector('[data-deploy-expires]');
    if (exp) exp.textContent = `Expires in ${countdown(card.expires_at, ctx.now)}`;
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
  head.appendChild(el('span', { className: 'eyebrow' }, 'Update staged'));
  const exp = el('span', { className: 'deploycard-expires' }, `Expires in ${countdown(card.expires_at, ctx.now)}`);
  exp.setAttribute('data-deploy-expires', '');
  head.appendChild(exp);
  wrap.appendChild(head);

  wrap.appendChild(claimedBlock(card));

  const inventory = el('div', { className: 'deploycard-inventory' }, inventoryLine(card.targets));
  inventory.setAttribute('data-deploy-inventory', '');
  wrap.appendChild(inventory);

  const serialRow = el('div', { className: 'deploycard-row' });
  serialRow.appendChild(el('span', { className: 'deploycard-label' }, 'Serial'));
  const serialVal = el('span', { className: 'deploycard-serial-value' }, String(card.serial));
  serialVal.setAttribute('data-deploy-serial-value', '');
  serialRow.appendChild(serialVal);
  wrap.appendChild(serialRow);

  const consequence = el('p', { className: 'deploycard-fine' },
    card.watchdog ? SENTENCE.withWatchdog : SENTENCE.withoutWatchdog);
  consequence.setAttribute('data-deploy-consequence', '');
  wrap.appendChild(consequence);

  wrap.appendChild(detailsBlock(card));

  if (ctx.result) {
    wrap.append(...resultLines(ctx.result, leadsWithWarning));
  } else if (ctx.checking) {
    wrap.appendChild(checkingLine());
  } else {
    wrap.appendChild(approveSection(card, h));
  }

  return wrap;
}

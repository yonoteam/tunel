/**
 * The deploy card: a build root has quarantined and is offering the phone as
 * something to install as `tunel-cp` and `tunneld`.
 *
 * This is the highest-consequence tap in the app — higher than an approval
 * card, which only ever grants a resident authority the operator already has.
 * This one installs software as root, and (for a PWA bundle) extends to
 * whatever it approves the code that will hold and use this very phone's
 * keys from then on. Three operator decisions, taken with both sides of each
 * argument in front of them, shape everything below and are not reopened
 * here:
 *
 * - **The card is a block above the session rows, not a floating sheet or a
 *   full screen.** `renderModelList` (`list.ts`) draws it as a slot right
 *   under the app bar, pushing the rows down — so the sessions it might
 *   affect stay in view the whole time it is being read, and there is no
 *   navigation branch to get this wrong.
 * - **The approve gesture is slide, then a PIN — not a tap**, a deliberate
 *   departure from `approval.ts`'s "cards are tapped, not slid" rule. See the
 *   comment beside the `slideToConfirm` call below for why.
 * - **The PIN is digits only.** `deploy-identity.ts`'s own comment on
 *   `wrapDeployKey` says the same: with a PIN this short, the Argon2id cost
 *   parameters are the entire margin against an offline guess of a stolen
 *   wrapped blob, and narrowing the alphabet to digits was taken knowing
 *   that. This view enforces it by stripping anything else as it is typed,
 *   not by rejecting the keystroke — a stray character disappears rather
 *   than jamming the field.
 *
 * A fourth decision governs what this view does *not* draw: no list of which
 * residents are currently running. The session list the operator lands on
 * immediately before reaching this card already shows that — a second list
 * here would only ever be a stale copy of the one two centimetres below it.
 *
 * **The PIN input, and everything the slide arms, lives in a slot that is
 * not rebuilt on every render.** `renderModelList` calls `replaceChildren()`
 * on the whole screen on every activity map that changes, which — with one
 * resident working — is every few seconds. `renderDeployCard` is handed the
 * previous render's own node and reuses it whole when the card underneath it
 * has not changed (`refusalsBlock` in `list.ts` does the same thing for the
 * refusal banner, for the identical reason): rebuilding fresh here would
 * silently drop whatever digits the operator had typed, and on iOS would
 * also dismiss the keyboard mid-PIN.
 */

import { dismissible, el, clockTime } from './parts.js';
import { fileSize } from './files.js';
import { slideToConfirm } from './slider.js';
import type { Handlers } from './types.js';
import type { DeployTarget } from '../frame-body.js';

/** What a staged build is offered as, projected from `parseDeployCard`
 *  (`frame-body.ts`) rather than imported from it directly — this module
 *  draws a screen, not a wire shape, and the two are free to diverge the
 *  moment either side needs to. Field-for-field identical today. */
export interface DeployCardView {
  request_id: string;
  bundle_sha256: string;
  short_hash: string;
  serial: number;
  targets: DeployTarget[];
  staged_at: number;
  expires_at: number;
  provenance: string;
  /** The stager's own, unverified account of what this build is. Carried
   *  through exactly as `parseDeployCard` reads it — never checked against
   *  anything, which is the whole point of labelling it claimed. */
  claimed_commit?: string;
  claimed_summary?: string;
  /** True when the updater will put the previous build back by itself if no
   *  device confirms the new one. Absent from an older updater, which is
   *  exactly what the consequence line has to say. */
  watchdog?: boolean;
  /** True when an earlier rollback failed and was never followed by a
   *  confirmed install: the card leads with that. */
  previous_rollback_failed?: boolean;
}

/** What became of an install this device — or another one — approved,
 *  projected from `parseDeployResult` the same way. */
export interface DeployResultView {
  request_id: string;
  serial: number;
  outcome: string;
  message: string;
  candidate_build?: string;
  /** Open text. Only the two words below have a sentence of their own. */
  reason?: string;
  /** A failed rollback not yet followed by a confirmed install. Stored by the
   *  updater apart from the latest result, so it rides on every result. */
  outstanding_rollback_failure?: boolean;
}

/** The `reason` words a rolled-back result is drawn differently for. */
export const REASON_NO_DEVICE_REACHED = 'no_device_reached';
export const REASON_INSTALL_FAILED = 'install_failed';

/** Everything about this card that is not itself part of the staged build:
 *  a settled outcome if one has arrived, this device's own PIN-entry state,
 *  the clock to measure the expiry countdown against, and the previous
 *  render's node to carry forward. */
export interface DeployContext {
  result?: DeployResultView;
  /** True while this device's own submitted PIN is being unwrapped —
   *  Argon2id is real, measurable latency on a phone (see
   *  `DEPLOY_ARGON2_OPTS`'s own comment in `deploy-identity.ts`), not
   *  something to leave looking frozen. */
  verifying?: boolean;
  /** Set once this device's own PIN failed to unwrap the deploy key. Not a
   *  server refusal — nothing has left this device yet when this is true. */
  pinError?: boolean;
  /** True once this device approved this card and its updater has a
   *  watchdog, until a result for it arrives: the approve control gives way
   *  to "Checking the new build…" in the pending tone. */
  checking?: boolean;
  now: number;
  /** The node `renderDeployCard` returned last time this screen was drawn,
   *  or `null` on the first draw or once the card it names has changed.
   *  Passing the previous render's own node, rather than diffing props, is
   *  the same shape `refusalsBlock` (`list.ts`) already uses for a fold the
   *  operator has opened surviving a redraw. */
  previous: HTMLElement | null;
}

/** What one screen's worth of the deploy overlay is, as `list.ts` receives
 *  it — the card plus whatever this device knows about its outcome and its
 *  own PIN attempt. Absent entirely is the ordinary case: nothing staged. */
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

/** The sentence a result is drawn as. A word this build does not know is a
 *  failure named, with the updater's own message after it. */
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

/** `installed` is the one success; `refused` and `awaiting_commit` are not
 *  failures (nothing was changed, or the answer is not in yet) so they read as
 *  pending; anything else leaves the server in a state the operator did not
 *  ask for, so it reads as a halt. */
function outcomeClass(outcome: string): string {
  if (outcome === 'installed') return 'is-ok';
  if (outcome === 'refused' || outcome === 'awaiting_commit') return 'is-pending';
  return 'is-halt';
}

/** The failed-rollback warning. It has no ×: it stays until a later install
 *  is confirmed, and a control that hid it would be the thing the operator
 *  ruled out ("just reporting is too lax"). */
function rollbackWarning(text: string = SENTENCE.rollbackFailed): HTMLElement {
  const line = el('div', { className: 'statusbanner is-halt' }, text);
  line.setAttribute('data-deploy-rollback-warning', '');
  line.setAttribute('role', 'status');
  return line;
}

/** The banner for a settled or in-flight result, plus the standing warning
 *  when the updater says a rollback failure is still outstanding. A
 *  `rollback_failed` result is itself the warning, so it is not dismissible
 *  and the warning is not drawn twice. Red outcomes can be put away, keyed by
 *  the deploy and its outcome; grey and green ones carry no ×. */
function resultLines(r: DeployResultView, cardLeadsWithWarning = false): HTMLElement[] {
  const lines: HTMLElement[] = [];
  const banner = el('div', { className: `statusbanner ${outcomeClass(r.outcome)}` });
  banner.setAttribute('data-deploy-result', r.outcome);
  banner.setAttribute('role', 'status');
  const main = el('div', { className: 's-main' }, resultSentence(r));
  banner.appendChild(main);
  const red = outcomeClass(r.outcome) === 'is-halt' && r.outcome !== 'rollback_failed';
  if (!red || dismissible(banner, `deploy:${r.request_id}:${r.serial}:${r.outcome}`)) lines.push(banner);
  // Exactly one failure warning per card: a `rollback_failed` banner is one
  // itself, and a card that already leads with the warning draws no second.
  if (r.outstanding_rollback_failure && r.outcome !== 'rollback_failed' && !cardLeadsWithWarning) {
    lines.push(rollbackWarning());
  }
  // The updater's own account of the cause, beneath the exact sentence and
  // never inside it: the operator decides a failed rollback case by case.
  if (r.message && (r.outcome === 'rolled_back' || r.outcome === 'rollback_failed')) {
    const cause = el('div', { className: 'deploycard-cause' }, r.message);
    cause.setAttribute('data-deploy-cause', '');
    main.appendChild(cause);
  }
  return lines;
}

/** This device's own approval is out and the updater has said nothing yet:
 *  the same grey line `awaiting_commit` draws, with no × and no control, so
 *  the card no longer reads as waiting for a slide. */
function checkingLine(): HTMLElement {
  const banner = el('div', { className: 'statusbanner is-pending' });
  banner.setAttribute('data-deploy-checking', '');
  banner.setAttribute('role', 'status');
  banner.appendChild(el('div', { className: 's-main' }, SENTENCE.checking));
  return banner;
}

/** A result drawn on its own, for when no card is in memory (a device that
 *  connected after the deploy, or whose card has gone). Null when there is
 *  nothing to draw because the operator put the only line away. */
export function renderDeployStatus(r: DeployResultView): HTMLElement | null {
  const lines = resultLines(r);
  if (lines.length === 0) return null;
  const wrap = el('div', { className: 'deploystatus' });
  wrap.setAttribute('data-deploy-status', r.request_id);
  wrap.append(...lines);
  return wrap;
}

/** `Xm 0Ys`/`0Ys`/`expired` — coarse on purpose. This is a countdown someone
 *  glances at while deciding whether to bother reading the rest of the card,
 *  not a clock to set a watch by. */
function countdown(expiresAt: number, now: number): string {
  const ms = expiresAt - now;
  if (ms <= 0) return 'expired';
  const totalSec = Math.floor(ms / 1000);
  const mins = Math.floor(totalSec / 60);
  const secs = totalSec % 60;
  return mins > 0 ? `${mins}m ${String(secs).padStart(2, '0')}s` : `${secs}s`;
}

/** Identifies which build this card is about, plus whatever outcome it has
 *  settled to — the two things that, changed, mean this is genuinely a
 *  different card rather than the same one a moment later. `serial` alone
 *  would do for "which build," but a request_id-less key would let two
 *  different staging attempts at the same serial (a `cancel` and a re-stage)
 *  read as one.
 *
 *  Not exported. `list.ts` needs to know whether the deploy card it is about
 *  to draw will reuse `previousDeploy` *before* it decides how to touch
 *  `root`'s children — but it gets that answer by checking whether
 *  `renderDeployCard`'s own return value is `previousDeploy` by identity,
 *  not by recomputing this key a second time. A second, independent copy of
 *  this logic was tried and is worse than either copy being wrong alone: the
 *  two can silently disagree, and the failure is quiet — a caller that
 *  believes reuse happened while this function actually built fresh leaves
 *  an orphaned node nobody appends and the stale original sitting in the
 *  document, untouched and so *still* passing a value/focus assertion, for
 *  the wrong reason. */
function deployCardKey(card: DeployCardView, result?: DeployResultView, checking?: boolean): string {
  return [
    !result && checking ? 'checking' : '',
    card.request_id, card.serial, result?.outcome ?? '', result?.message ?? '', result?.reason ?? '',
    result?.outstanding_rollback_failure ? 'w' : '', card.watchdog ? 'd' : '',
    card.previous_rollback_failed ? 'f' : '',
  ].join(':');
}

/** The approve control: slide, then a PIN typed into a slot that survives a
 *  redraw. Built once per card and reused whole thereafter — see the module
 *  doc comment on why rebuilding it is the one thing this function must
 *  never do while a card is still open. */
function approveSection(card: DeployCardView, h: Handlers): HTMLElement {
  const section = el('div', { className: 'deploycard-approve' });
  section.setAttribute('data-deploy-approve-section', '');

  const pinField = el('div', { className: 'field deploycard-pin-field' });
  const pinInput = el('input') as HTMLInputElement;
  pinInput.type = 'text';
  pinInput.autocomplete = 'off';
  // Digits only (operator decision, 2026-08-20): `inputmode`/`pattern` are
  // what tell a phone's own keyboard to offer digits, but neither of them
  // stops a physical keyboard, a paste, or an autofill from putting anything
  // else in the field — so the `input` listener below strips it, rather than
  // this being purely advisory markup.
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

  // The deliberate departure from "cards are tapped, not slid"
  // (`approval.ts:1-27`): a deploy installs software as root and, for a PWA
  // bundle, extends to the very code that will hold and use this phone's
  // keys from then on — the highest-consequence action this app can take.
  // The slide's friction and the PIN that follows it are both wanted here,
  // specifically because a card is not enough on its own for this one
  // action; a future reader must not "fix" this back to a tap on the
  // strength of that module's header rule — the rule is right for every
  // other card, and this is the operator-approved exception to it
  // (2026-08-20), not an oversight.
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

/** Pushes the ephemeral, per-render facts — a verify in flight, a wrong PIN
 *  — onto whatever `approveSection` built, whether that section is brand new
 *  or the one being carried forward from the previous render. This is the
 *  only thing a reused render touches. */
function applyContext(wrap: HTMLElement, ctx: DeployContext): void {
  const section = wrap.querySelector('[data-deploy-approve-section]') as HTMLElement | null;
  if (!section) return; // A settled card draws no approve section at all.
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

/** What the stager says this build is, ahead of anything else on the card.
 *  Whether the stager said anything at all is told rather than left blank: a
 *  card with neither claim says so, instead of reading as nothing hidden. */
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

/** "3 targets · 10.5 MB": how much is being installed, never as files. */
function inventoryLine(targets: DeployTarget[]): string {
  const total = targets.reduce((sum, t) => sum + t.bytes, 0);
  return `${targets.length} ${targets.length === 1 ? 'target' : 'targets'} · ${fileSize(total)}`;
}

/** The audit facts, closed until opened. A `<details>` keeps its open state on
 *  the node, so a reused card keeps it too. */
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

  // The commit is provenance: the stager's own word for where the bytes came
  // from, kept with the other audit facts rather than ahead of the summary.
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

/** One deploy card, as the overlay slot in `renderModelList` shows it:
 *  everything quarantine itself measured (the hash, the serial, the target
 *  list, the timing), the stager's own unverified claims, the fine print,
 *  and — while nothing has settled yet — the slide-then-PIN approve control.
 *  A settled `result` replaces that control with a banner: there is nothing
 *  left to decide, only what became of the decision already made. */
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

  // The card leads with the earlier failure, unless this very result is a
  // rollback failure: its banner is then the one warning on the card.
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

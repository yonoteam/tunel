// @vitest-environment jsdom
// Deploy approval requires a slide followed by a PIN because it installs
// software with root authority.
import { test, expect, vi, beforeEach } from 'vitest';
import { renderLanding } from '../helpers/landing.js';
import {
  renderDeployCard, renderDeployStatus, COMMIT_WINDOW_MINUTES,
  type DeployCardView, type DeployContext,
} from '../../src/views/deploy.js';
import type { ListView, ModelRow } from '../../src/views/types.js';
import { slide, tapKnob } from '../gesture.js';
import { clockTime, pruneUnfolded } from '../../src/views/parts.js';

const NOW = 1_700_000_000_000;

const h = {
  onOpenModel: vi.fn(), onBack: vi.fn(), onSend: vi.fn(), onStop: vi.fn(),
  onSetNotify: vi.fn(),
  onOpenBrowser: vi.fn(), onBrowse: vi.fn(), onLaunch: vi.fn(), onCloseBrowser: vi.fn(), onResume: vi.fn(),
  onToggleEdit: vi.fn(), onConfirmForget: vi.fn(), onForget: vi.fn(), onApproval: vi.fn(),
  onDraftChanged: vi.fn(), onDeployApprove: vi.fn(),
};
beforeEach(() => {
  for (const f of Object.values(h)) (f as ReturnType<typeof vi.fn>).mockClear();
  // Forget every opened disclosure, so no test starts with another's state.
  pruneUnfolded(document.createElement('div'));
});

const listView = (over: Partial<ListView> = {}): ListView =>
  ({ editing: false, confirming: null, notify: new Set(), ...over });

const rows: ModelRow[] = [
  { id: 'tunel-2f3a', state: 'running', last_activity: NOW - 8_000,
    dir: '/home/op/Programs/my_projects/tunel', created_at: NOW - 3_600_000,
    harness: 'claude-code' },
];

const CARD: DeployCardView = {
  request_id: 'req-1',
  bundle_sha256: 'a1'.repeat(32),
  serial: 7,
  targets: [
    { name: 'tunneld', bytes: 5_400_000 },
    { name: 'pwa', bytes: 210_000 },
  ],
  staged_at: NOW - 60_000,
  expires_at: NOW + 14 * 60_000 + 30_000,
  provenance: 'tunel-resident@tunel unit',
  claimed_commit: 'a1b2c3d fix: h2 0.4.16',
  claimed_summary: 'closes an advisory in the vendored h2 crate',
};

function renderWith(root: HTMLElement, over: Partial<Parameters<typeof renderLanding>[8]> = {}, now = NOW): void {
  renderLanding(root, rows, 'live', h, undefined, undefined, now, listView(),
    { card: CARD, ...over });
}

// Mutation: append the card after the rows.
// The `[data-deploy-request]` node then follows `.workspace-card`, failing the ordering assertion.
test('the deploy card sits above the session rows and shows the non-negotiable fields', () => {
  const root = document.createElement('div');
  renderWith(root);

  const card = root.querySelector('[data-deploy-request="req-1"]') as HTMLElement;
  expect(card).toBeTruthy();
  const firstRow = root.querySelector('.workspace-card') as HTMLElement;
  expect(firstRow).toBeTruthy();
  expect(card.compareDocumentPosition(firstRow) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();

  // The full hash identifies the quarantined bundle for comparison with the computer's logs.
  const facts = card.querySelector('[data-deploy-details] [data-unfold-text]')!.textContent!;
  expect(facts).toContain(`Bundle ${CARD.bundle_sha256}`);
  expect(facts).toContain('Serial 7');

  expect(card.querySelector('[data-deploy-unverified]')).toBeNull();
  expect(card.textContent).not.toContain('Claimed by the stager');
  expect(card.querySelector('[data-deploy-claimed-summary]')!.textContent).toBe(CARD.claimed_summary);
});

const WORDS = {
  rollback: 'Restarts Tunel. Rolls back if no device opens the new version within 5 minutes.',
  none: 'Restarts Tunel. No automatic rollback on this computer.',
  checking: 'Checking the new version…',
  installed: 'Deploy installed.',
  plain: 'Deploy rolled back. The previous version is restored.',
  failed: 'Rollback failed. The previous version could not be restored.',
  lastFailed: 'The last rollback failed.',
};

const draw = (card: DeployCardView, ctx: Partial<DeployContext> = {}): HTMLElement =>
  renderDeployCard(card, h, { now: NOW, previous: null, ...ctx });

/** A result banner's outcome sentence: the line's first text, inside the ▸'s
 *  message when the banner has one, without the cause, the explanation or
 *  the ×. */
const sentenceOf = (banner: HTMLElement): string | null =>
  (banner.querySelector('.s-main .unfold-msg') ?? banner.querySelector('.s-main'))!.firstChild!.textContent;

// Mutation: drop the Total line from `factsText`.
test('the target count and serial are inside the card\'s details', () => {
  const card = draw({ ...CARD, watchdog: true });
  const summary = card.querySelector('[data-deploy-claimed-summary]') as HTMLElement;
  const consequence = card.querySelector('[data-deploy-consequence]') as HTMLElement;
  expect(summary.compareDocumentPosition(consequence) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  const facts = card.querySelector('[data-deploy-details] [data-unfold-text]')!.textContent!;
  expect(facts.split('\n')).toContain('Total 2 targets · 5.4 MB');
  expect(facts.split('\n')).toContain('Serial 7');
  expect(facts).not.toMatch(/files/);
  expect(consequence.textContent).not.toMatch(/targets|Serial/);
});

// Mutation: ignore `watchdog` and always print one consequence sentence.
// Mutation: write the minutes as a literal other than the window constant.
test('the consequence line follows the watchdog flag, with the spec sentences', () => {
  expect(COMMIT_WINDOW_MINUTES).toBe(5);
  expect(draw({ ...CARD, watchdog: true }).querySelector('[data-deploy-consequence]')!.textContent).toBe(WORDS.rollback);
  expect(draw(CARD).querySelector('[data-deploy-consequence]')!.textContent).toBe(WORDS.none);
  expect(draw({ ...CARD, watchdog: false }).querySelector('[data-deploy-consequence]')!.textContent).toBe(WORDS.none);
});

// Mutation: open the facts disclosure at creation (`d.open = true`).
test('the update card\'s facts are behind a ▸ that starts closed', () => {
  const card = draw(CARD);
  const details = card.querySelector('details[data-deploy-details]') as HTMLDetailsElement;
  expect(details.classList.contains('unfold')).toBe(true);
  expect(details.open).toBe(false);
  expect(details.getAttribute('data-unfold')).toBe('deploy-facts:req-1:7');
  expect(card.querySelector('[data-deploy-claimed]')!.contains(details)).toBe(true);
  const summary = details.querySelector('summary')!;
  expect(summary.querySelector('svg.tri')).not.toBeNull();
  expect(summary.querySelector('.unfold-msg')!.textContent).toBe(CARD.claimed_summary);
  expect(card.textContent).not.toContain('Technical details');
  expect(details.querySelector('[data-unfold-text]')!.textContent).toBe([
    `Bundle ${CARD.bundle_sha256}`,
    'tunneld 5.1 MB',
    'pwa 205 KB',
    'Total 2 targets · 5.4 MB',
    'Serial 7',
    CARD.claimed_commit,
    `Staged ${clockTime(CARD.staged_at)}`,
    `Staging origin (unverified hint): ${CARD.provenance}`,
  ].join('\n'));
  const bare = draw({ ...CARD, request_id: 'bare', claimed_commit: undefined, claimed_summary: undefined });
  const bareFacts = bare.querySelector('[data-deploy-details]') as HTMLDetailsElement;
  expect(bareFacts.querySelector('.unfold-msg')!.textContent).toBe('No summary was given.');
  expect(bareFacts.querySelector('[data-unfold-text]')!.textContent).not.toContain(CARD.claimed_commit!);
});

// The landing redraws on every activity update.
// Mutation: key the facts disclosure by something a rebuild changes
// (`deploy-facts:${card.request_id}:${card.serial}:${Math.random()}`).
test('an opened facts ▸ stays open when the activity map redraws the landing', () => {
  const root = document.createElement('div');
  renderWith(root);
  const opened = root.querySelector('[data-deploy-details]') as HTMLDetailsElement;
  opened.open = true;
  opened.dispatchEvent(new Event('toggle'));
  renderWith(root, {}, NOW + 9_000);
  pruneUnfolded(root);
  expect((root.querySelector('[data-deploy-details]') as HTMLDetailsElement).open, 'a redraw').toBe(true);
  renderWith(root, { result: { request_id: 'req-1', serial: 7, outcome: 'awaiting_commit', message: '' } }, NOW + 18_000);
  pruneUnfolded(root);
  const rebuilt = root.querySelector('[data-deploy-details]') as HTMLDetailsElement;
  expect(rebuilt, 'the card was rebuilt').not.toBe(opened);
  expect(rebuilt.open, 'a rebuilt card').toBe(true);
  renderLanding(root, rows, 'live', h, undefined, undefined, NOW + 27_000, listView());
  pruneUnfolded(root);
  renderWith(root, {}, NOW + 36_000);
  expect((root.querySelector('[data-deploy-details]') as HTMLDetailsElement).open, 'the card came back').toBe(false);
});

// Mutation: rebuild on a clock update or include disclosure state in the key.
test('a redraw keeps an opened disclosure and the typed PIN', () => {
  const first = draw(CARD);
  (first.querySelector('details[data-deploy-details]') as HTMLDetailsElement).open = true;
  slide(first.querySelector('[data-deploy-slide]') as HTMLElement);
  const pin = first.querySelector('[data-deploy-pin]') as HTMLInputElement;
  pin.value = '12';
  pin.dispatchEvent(new Event('input'));
  const second = draw(CARD, { previous: first, now: NOW + 9_000 });
  expect(second).toBe(first);
  expect((second.querySelector('details[data-deploy-details]') as HTMLDetailsElement).open).toBe(true);
  expect((second.querySelector('[data-deploy-pin]') as HTMLInputElement).value).toBe('12');
});

// Mutation: ignore `previous_rollback_failed`.
test('after a failed rollback the card leads with one plain line and keeps the ordinary slide', () => {
  const card = draw({ ...CARD, watchdog: true, previous_rollback_failed: true });
  const lead = card.querySelector('[data-deploy-rollback-warning]') as HTMLElement;
  expect(lead.textContent).toBe(WORDS.lastFailed);
  expect(lead.querySelector('[data-dismiss]')).toBeNull();
  expect(card.firstElementChild!.contains(lead) || card.firstElementChild === lead).toBe(true);
  expect(card.querySelector('[data-deploy-slide]')!.textContent).toContain('Slide to approve');
  expect(card.textContent).not.toContain('whatever is running');
  expect(card.textContent).not.toContain('Install over');
});

const result = (outcome: string, extra: Record<string, unknown> = {}) =>
  ({ request_id: 'req-1', serial: 7, outcome, message: '', ...extra });

// Mutation: treat `awaiting_commit` as an unknown outcome.
test('awaiting_commit is "Checking the new version…", pending, never red, no ×', () => {
  const banner = draw(CARD, { result: result('awaiting_commit') }).querySelector('[data-deploy-result]') as HTMLElement;
  expect(banner.textContent).toBe(WORDS.checking);
  expect(banner.classList.contains('is-pending')).toBe(true);
  expect(banner.classList.contains('is-halt')).toBe(false);
  expect(banner.querySelector('[data-dismiss]')).toBeNull();
});

// Between local approval and the updater's reply, hide approval controls
// and display pending status. Include `checking` in `deployCardKey` so
// clearing it rebuilds the controls rather than reusing the pending node.
// Mutations: omit the `ctx.checking` branch or omit `checking` from the key.
// The first mutation leaves approval controls present, failing the null assertions.
// The second reuses the pending node after checking clears, failing the final
// slide-presence assertion.
test('an approved watchdog card says "Checking the new version…" until a result, with no control armed', () => {
  const root = document.createElement('div');
  renderWith(root, { card: { ...CARD, watchdog: true }, checking: true });
  expect(root.querySelector('[data-deploy-approve-section]')).toBeNull();
  expect(root.querySelector('[data-deploy-slide]')).toBeNull();
  expect(root.querySelector('[data-deploy-pin]')).toBeNull();
  const line = root.querySelector('[data-deploy-checking]') as HTMLElement;
  expect(line.textContent).toBe(WORDS.checking);
  expect(line.classList.contains('is-pending')).toBe(true);
  expect(line.querySelector('[data-dismiss]')).toBeNull();
  const settled = draw({ ...CARD, watchdog: true }, { checking: true, result: result('awaiting_commit') });
  expect(settled.querySelector('[data-deploy-checking]')).toBeNull();
  expect(settled.querySelector('[data-deploy-result="awaiting_commit"]')!.textContent).toBe(WORDS.checking);
  const checkingNode = draw({ ...CARD, watchdog: true }, { checking: true });
  const back = draw({ ...CARD, watchdog: true }, { checking: false, previous: checkingNode });
  expect(back.querySelector('[data-deploy-slide]')).toBeTruthy();
});

test('installed draws "Deploy installed", green, no ×', () => {
  const banner = draw(CARD, { result: result('installed') }).querySelector('[data-deploy-result]') as HTMLElement;
  expect(banner.textContent).toBe(WORDS.installed);
  expect(banner.classList.contains('is-ok')).toBe(true);
  expect(banner.querySelector('[data-dismiss]')).toBeNull();
});

// Mutation: vary the rollback sentence by the no-device reason.
test('rolled_back draws one sentence whatever the reason', () => {
  const said = (reason?: string) => draw(CARD, { result: result('rolled_back', reason === undefined ? {} : { reason }) })
    .querySelector('[data-deploy-result] .s-main')!.firstChild!.textContent;
  expect(said('no_device_reached')).toBe(WORDS.plain);
  expect(said('install_failed')).toBe(WORDS.plain);
  expect(said('something_new')).toBe(WORDS.plain);
  expect(said()).toBe(WORDS.plain);
});

test('rollback_failed draws the failure sentence and cannot be put away', () => {
  const banner = draw(CARD, { result: result('rollback_failed') }).querySelector('[data-deploy-result]') as HTMLElement;
  expect(banner.textContent).toBe(WORDS.failed);
  expect(banner.classList.contains('is-halt')).toBe(true);
  expect(banner.querySelector('[data-dismiss]')).toBeNull();
});

// An outstanding rollback failure may belong to another deploy.
// A clean rollback must not hide it. Mutation: derive the warning
// from the current outcome instead of the outstanding-failure flag.
test('an outstanding failure warns on any result, and the warning has no ×', () => {
  for (const outcome of ['installed', 'rolled_back', 'awaiting_commit', 'refused']) {
    const node = draw({ ...CARD, request_id: `r-${outcome}` },
      { result: { ...result(outcome), request_id: `r-${outcome}`, outstanding_rollback_failure: true } });
    const warn = node.querySelector('[data-deploy-rollback-warning]') as HTMLElement;
    expect(warn, outcome).toBeTruthy();
    expect(warn.textContent).toBe(WORDS.failed);
    expect(warn.querySelector('[data-dismiss]'), outcome).toBeNull();
  }
  const none = draw(CARD, { result: result('installed', { outstanding_rollback_failure: false }) });
  expect(none.querySelector('[data-deploy-rollback-warning]')).toBeNull();
});

// Mutation: suppress status when no card is in memory.
test('a result with no card in memory is drawn as a status line', () => {
  const line = renderDeployStatus(result('rolled_back', { reason: 'no_device_reached' }))!;
  expect(line.querySelector('[data-deploy-result="rolled_back"] .s-main')!.firstChild!.textContent).toBe(WORDS.plain);
  expect(line.querySelector('[data-deploy-approve-section]')).toBeNull();
  const checking = renderDeployStatus(result('awaiting_commit'))!;
  expect(checking.textContent).toBe(WORDS.checking);
  const warned = renderDeployStatus(result('installed', { outstanding_rollback_failure: true }))!;
  expect(warned.querySelector('[data-deploy-rollback-warning]')!.querySelector('[data-dismiss]')).toBeNull();
  expect(warned.querySelector('[data-deploy-result="installed"]')!.textContent).toBe(WORDS.installed);
});

test('the status line at a different request, put away, stays away only for its own request', () => {
  const a = result('rolled_back', { request_id: 'status-a' });
  (renderDeployStatus(a)!.querySelector('[data-dismiss]') as HTMLElement).click();
  expect(renderDeployStatus(a)).toBeNull();
  expect(renderDeployStatus({ ...a, request_id: 'status-b' })).not.toBeNull();
});

// Mutation: omit the no-summary placeholder in `claimedBlock`.
// The block would then have no text at all, and the first assertion fails.
test('a card with no claimed commit or summary still says so, empty', () => {
  const root = document.createElement('div');
  const bare: DeployCardView = { ...CARD, claimed_commit: undefined, claimed_summary: undefined };
  renderLanding(root, rows, 'live', h, undefined, undefined, NOW, listView(), { card: bare });

  const claimed = root.querySelector('[data-deploy-claimed]') as HTMLElement;
  expect(claimed.querySelector('summary')!.textContent).toBe('No summary was given.');
  expect(root.querySelector('[data-deploy-unverified]')).toBeNull();
});

// A stationary tap must not permit deploy approval.
// Mutation: omit `SLIDE_THRESHOLD` in `slider.ts`, enabling the PIN
// from a bare tap and making `onDeployApprove` reachable without a slide.
// The PIN-disabled assertion fails. The slider unit test checks the threshold directly.
test('a tap on the slider does not arm the PIN field', () => {
  const root = document.createElement('div');
  renderWith(root);
  const track = root.querySelector('[data-deploy-slide]') as HTMLElement;
  tapKnob(track);

  const pin = root.querySelector('[data-deploy-pin]') as HTMLInputElement;
  expect(pin.disabled).toBe(true);
  const submit = root.querySelector('[data-deploy-submit]') as HTMLButtonElement;
  expect(submit.disabled).toBe(true);
  expect(h.onDeployApprove).not.toHaveBeenCalled();
});

// The jsdom gesture uses the document fallback because pointer capture
// is unavailable. Mutation: send `card.serial` instead of `card.request_id`.
// The callback-arguments assertion fails on its first argument.
test('slide then PIN calls onDeployApprove with the typed PIN', () => {
  const root = document.createElement('div');
  renderWith(root);
  const track = root.querySelector('[data-deploy-slide]') as HTMLElement;
  slide(track);

  const pin = root.querySelector('[data-deploy-pin]') as HTMLInputElement;
  expect(pin.disabled).toBe(false);
  pin.value = '4242';
  pin.dispatchEvent(new Event('input'));

  const submit = root.querySelector('[data-deploy-submit]') as HTMLButtonElement;
  expect(submit.disabled).toBe(false);
  submit.click();

  expect(h.onDeployApprove).toHaveBeenCalledTimes(1);
  expect(h.onDeployApprove).toHaveBeenCalledWith('req-1', '4242');
});

// Mutation: omit the non-digit replacement in the input listener.
// The field retains letters, failing the PIN-value assertion.
test('the PIN field strips anything that is not a digit as it is typed', () => {
  const root = document.createElement('div');
  renderWith(root);
  slide(root.querySelector('[data-deploy-slide]') as HTMLElement);

  const pin = root.querySelector('[data-deploy-pin]') as HTMLInputElement;
  pin.value = '12ab34';
  pin.dispatchEvent(new Event('input'));
  expect(pin.value).toBe('1234');
});

// Forcing `renderDeployCard` to build instead of reusing `ctx.previous`
// was observed to fail the PIN identity and focus assertions.
// The composer tests in `keyboard.test.ts` check the same focus constraint.
test('a redraw with the same card leaves a half-typed PIN and its focus alone', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  renderWith(root);

  slide(root.querySelector('[data-deploy-slide]') as HTMLElement);
  const pin = root.querySelector('[data-deploy-pin]') as HTMLInputElement;
  pin.value = '99';
  pin.dispatchEvent(new Event('input'));
  pin.focus();
  expect(document.activeElement).toBe(pin);

  // Simulate an unrelated activity update with the same card.
  renderWith(root, {}, NOW + 5_000);

  const after = root.querySelector('[data-deploy-pin]') as HTMLInputElement;
  expect(after).toBe(pin);
  expect(after.value).toBe('99');
  expect(document.activeElement).toBe(after);      // Losing focus dismisses the iOS keyboard.
  // The countdown must still update while the PIN node is reused.
  const expires = root.querySelector('[data-deploy-expires]')!.textContent;
  expect(expires).toContain('14m');

  root.remove();
});

// Forcing `reuseDeploy` false in `list.ts` made the focus assertion fail:
// `root.replaceChildren()` briefly detached the reused PIN node, preserving
// its value but losing focus. That detachment dismisses the iOS keyboard.
// Recomputing a separate reuse key did not reproduce the failure: the list
// kept the old node while `renderDeployCard` built an unmounted replacement.
// Compare the returned node with `previousDeploy` by identity once to avoid
// those inconsistent decisions.
//
// A wrong PIN is a local unwrap error reported through `pinError`, with
// nothing sent to the server. Keep the field armed and preserve its value
// so retry needs no second slide. Mutation: read `ctx.result` instead of
// `ctx.pinError` in `applyContext`.
// The error stays hidden, failing the visible-error assertion.
test('a wrong PIN shows an error and keeps the field open for another try', () => {
  const root = document.createElement('div');
  renderWith(root);
  slide(root.querySelector('[data-deploy-slide]') as HTMLElement);
  const pin = root.querySelector('[data-deploy-pin]') as HTMLInputElement;
  pin.value = '0000';
  pin.dispatchEvent(new Event('input'));
  (root.querySelector('[data-deploy-submit]') as HTMLButtonElement).click();
  expect(h.onDeployApprove).toHaveBeenCalledWith('req-1', '0000');

  renderWith(root, { pinError: true });

  const error = root.querySelector('[data-deploy-pin-error]') as HTMLElement;
  expect(error.hidden).toBe(false);
  const pinAfter = root.querySelector('[data-deploy-pin]') as HTMLInputElement;
  expect(pinAfter.value).toBe('0000');
  expect(pinAfter.disabled).toBe(false);
  const submitAfter = root.querySelector('[data-deploy-submit]') as HTMLButtonElement;
  expect(submitAfter.disabled).toBe(false);
});

// Argon2id unwrapping takes measurable time. Show progress and disable
// resubmission so the button does not appear unresponsive.
// Mutation: omit `Boolean(ctx.verifying)` from the disable condition.
// Submit stays tappable during verification, failing the submit-disabled assertion.
test('a PIN being verified disables the submit control and says so', () => {
  const root = document.createElement('div');
  renderWith(root);
  slide(root.querySelector('[data-deploy-slide]') as HTMLElement);
  const pin = root.querySelector('[data-deploy-pin]') as HTMLInputElement;
  pin.value = '1357';
  pin.dispatchEvent(new Event('input'));

  renderWith(root, { verifying: true });

  const verifying = root.querySelector('[data-deploy-verifying]') as HTMLElement;
  expect(verifying.hidden).toBe(false);
  const submit = root.querySelector('[data-deploy-submit]') as HTMLButtonElement;
  expect(submit.disabled).toBe(true);
  const pinAfter = root.querySelector('[data-deploy-pin]') as HTMLInputElement;
  expect(pinAfter.disabled).toBe(true);
  expect(pinAfter.value).toBe('1357');
});

// A settled deploy has no remaining decision.
// Mutation: keep `approveSection` when `ctx.result` is set.
// The section remains present, failing the approve-section null assertion.
test('a settled result replaces the approve control with the outcome', () => {
  const root = document.createElement('div');
  renderWith(root, { result: { request_id: 'req-1', serial: 7, outcome: 'installed', message: '' } });

  const banner = root.querySelector('[data-deploy-result="installed"]') as HTMLElement;
  expect(banner).toBeTruthy();
  expect(banner.textContent).toBe('Deploy installed.');
  expect(root.querySelector('[data-deploy-approve-section]')).toBeNull();
  expect(root.querySelector('[data-deploy-slide]')).toBeNull();
});

// Display unknown outcomes for forward compatibility with newer updaters.
// Mutation: return `undefined` instead of the fallback in `resultSentence`.
// The banner reads undefined or throws, failing the unknown-outcome text assertion.
test('an outcome word this build does not know still renders something legible', () => {
  const root = document.createElement('div');
  renderWith(root, { result: { request_id: 'req-1', serial: 7, outcome: 'quarantined', message: 'held for review' } });
  const banner = root.querySelector('[data-deploy-result="quarantined"]') as HTMLElement;
  expect(sentenceOf(banner)).toBe('Deploy failed.');
  expect(banner.querySelector('[data-unfold-text]')!.textContent).toBe(
    'The updater reported an outcome this app does not know.\n\noutcome: quarantined\nreason: none\nmessage: held for review');
});

// Deploys require no running resident. Draw the card before
// the landing draws the card whatever the resident list holds.
// Mutation: move card rendering below that early return.
// An empty server never displays the card, failing the first presence assertion.
test('the deploy card still shows on an otherwise empty session list', () => {
  const root = document.createElement('div');
  renderLanding(root, [], 'live', h, undefined, undefined, NOW, listView(), { card: CARD });
  expect(root.querySelector('[data-deploy-request="req-1"]')).toBeTruthy();
  expect(root.querySelector('.workspace-empty')).toBeTruthy();
});

test('renderDeployCard returns the previous node unchanged when the key matches', () => {
  const ctx1: DeployContext = { now: NOW, previous: null };
  const first = renderDeployCard(CARD, h, ctx1);
  const ctx2: DeployContext = { now: NOW + 1_000, previous: first };
  const second = renderDeployCard(CARD, h, ctx2);
  expect(second).toBe(first);
});

// Red deploy outcomes need the common 44px dismiss control.
test('a red deploy outcome can be put away; green and grey ones have no ×', () => {
  const card = (result: { outcome: string; message: string }, previous: HTMLElement | null = null, c = CARD) =>
    renderDeployCard(c, h, { result: { request_id: c.request_id, serial: c.serial, ...result }, now: NOW, previous });
  expect(card({ outcome: 'installed', message: '' }).querySelector('[data-dismiss]')).toBeNull();
  const refused = card({ outcome: 'refused', message: '' });
  expect(refused.querySelector('[data-dismiss]')).toBeNull();
  expect(refused.querySelector('[data-deploy-result]')?.textContent).toBe('Not installed.');

  const rolled = card({ outcome: 'rolled_back', message: '' });
  (rolled.querySelector('[data-deploy-result] [data-dismiss]') as HTMLElement).click();
  expect(rolled.querySelector('[data-deploy-result]')).toBeNull();
  // Dismissal must apply to a rebuilt card as well as a reused one.
  expect(card({ outcome: 'rolled_back', message: '' }, rolled).querySelector('[data-deploy-result]')).toBeNull();
  expect(card({ outcome: 'rolled_back', message: '' }).querySelector('[data-deploy-result]')).toBeNull();
  const next = { ...CARD, request_id: 'req-2' };
  expect(card({ outcome: 'rolled_back', message: '' }, null, next).querySelector('[data-deploy-result]')).not.toBeNull();
  expect(card({ outcome: 'quarantined', message: '' }, null, { ...CARD, request_id: 'req-3' })
    .querySelector('[data-deploy-result]')?.textContent).toBe('Deploy failed.');
});

const WARN = '[data-deploy-rollback-warning]';

// Mutation: omit `cardLeadsWithWarning` in `resultLines`, duplicating
// the warning for `awaiting_commit` with an outstanding failure.
test('the failure warning is drawn exactly once, whatever combination of flags arrives', () => {
  const flagged = { ...CARD, watchdog: true, previous_rollback_failed: true };
  const cases: [string, DeployCardView, Record<string, unknown> | undefined][] = [
    ['card flag only', flagged, undefined],
    ['card flag + awaiting_commit + outstanding', flagged, result('awaiting_commit', { outstanding_rollback_failure: true })],
    ['card flag + installed + outstanding', flagged, result('installed', { outstanding_rollback_failure: true })],
    ['card flag + rollback_failed', flagged, result('rollback_failed')],
    ['card flag + rollback_failed + outstanding', flagged, result('rollback_failed', { outstanding_rollback_failure: true })],
    ['outstanding only, rolled_back', CARD, result('rolled_back', { outstanding_rollback_failure: true })],
    ['outstanding only, rollback_failed', CARD, result('rollback_failed', { outstanding_rollback_failure: true })],
  ];
  for (const [name, card, res] of cases) {
    const node = draw(card, res ? { result: res as never } : {});
    const text = node.textContent ?? '';
    const sentences = text.split(WORDS.failed).length - 1 + text.split(WORDS.lastFailed).length - 1;
    expect(sentences, name).toBe(1);
    expect(node.querySelectorAll(`${WARN}, [data-deploy-result="rollback_failed"]`).length, name).toBe(1);
  }
});

// Mutation: never draw the ▸ (`if (false)` in place of the message check).
test('a refused update keeps the updater\'s message behind the ▸', () => {
  const MSG = 'the inner signature did not verify against any trusted deploy key';
  for (const reason of ['key_not_trusted', undefined, 'a_word_from_a_newer_updater']) {
    const id = `msg-${reason ?? 'none'}`;
    const banner = draw({ ...CARD, request_id: id },
      { result: result('refused', { request_id: id, message: MSG, ...(reason ? { reason } : {}) }) })
      .querySelector('[data-deploy-result="refused"]') as HTMLElement;
    const d = banner.querySelector('.s-main > details.unfold') as HTMLDetailsElement;
    expect(d, `${reason}`).not.toBeNull();
    expect(d.open).toBe(false);
    expect(d.getAttribute('data-unfold')).toBe(`deploy-result:${id}:7:refused`);
    expect(sentenceOf(banner), `${reason}`).toBe(reason === 'key_not_trusted'
      ? 'Not installed. This device’s deploy key is not trusted.' : 'Not installed.');
    expect(d.querySelector('summary')!.textContent, `${reason}`).not.toContain(MSG);
    expect(d.querySelector('[data-unfold-text]')!.textContent).toBe(
      `The updater refused the deploy.\n\noutcome: refused\nreason: ${reason ?? 'none'}\nmessage: ${MSG}`);
    expect(banner.querySelector('[data-deploy-message]')).toBeNull();
  }
  // A grey line has no ×, so the ▸ is the banner's only control.
  const bare = draw({ ...CARD, request_id: 'bare' }, { result: result('refused', { request_id: 'bare', message: '' }) });
  expect(bare.querySelector('[data-deploy-result] details.unfold')).toBeNull();
  // Installed and checking have no lead, so their message is not drawn at all.
  for (const outcome of ['installed', 'awaiting_commit']) {
    const node = draw({ ...CARD, request_id: outcome }, { result: result(outcome, { request_id: outcome, message: 'installed' }) });
    expect(node.querySelector('[data-deploy-result] details.unfold'), outcome).toBeNull();
    expect(node.querySelector('[data-deploy-result]')!.textContent, outcome)
      .toBe(outcome === 'installed' ? 'Deploy installed.' : 'Checking the new version…');
  }
});

// The cause is the word's sentence beneath the fixed one, inside the ▸'s
// message so it stays with the sentence.
// Mutation: put the updater's message in the cause line.
test('a rollback says its cause in words and keeps the updater\'s message behind the ▸', () => {
  const MSG = 'tunneld did not answer in time';
  const rolled = draw({ ...CARD, request_id: 'rb' },
    { result: result('rolled_back', { request_id: 'rb', message: MSG, reason: 'restart_failed' }) })
    .querySelector('[data-deploy-result="rolled_back"]') as HTMLElement;
  const d = rolled.querySelector('.s-main > details.unfold') as HTMLDetailsElement;
  expect(sentenceOf(rolled)).toBe('Deploy rolled back. The previous version is restored.');
  const cause = d.querySelector('summary [data-deploy-cause]') as HTMLElement;
  expect(cause.textContent).toBe('Tunel did not restart in time.');
  expect(d.querySelector('summary')!.textContent).not.toContain(MSG);
  expect(d.querySelector('[data-unfold-text]')!.textContent).toBe(
    `The updater rolled the deploy back.\n\noutcome: rolled_back\nreason: restart_failed\nmessage: ${MSG}`);
  expect(rolled.lastElementChild!.hasAttribute('data-dismiss')).toBe(true);

  const failed = draw({ ...CARD, request_id: 'rf' },
    { result: result('rollback_failed', { request_id: 'rf', message: MSG, reason: 'something_new' }) })
    .querySelector('[data-deploy-result="rollback_failed"]') as HTMLElement;
  expect(sentenceOf(failed)).toBe('Rollback failed. The previous version could not be restored.');
  expect(failed.querySelector('[data-deploy-cause]')).toBeNull();
  expect(failed.querySelector('[data-unfold-text]')!.textContent).toBe(
    `The updater could not restore the previous version.\n\noutcome: rollback_failed\nreason: something_new\nmessage: ${MSG}`);
  const quiet = draw({ ...CARD, request_id: 'rq' },
    { result: result('rolled_back', { request_id: 'rq', message: '', reason: 'no_device_reached' }) });
  expect(quiet.querySelector('[data-deploy-result] details.unfold')).toBeNull();
  expect(quiet.querySelector('[data-deploy-cause]')!.textContent).toBe('No device opened the new version within 5 minutes.');
});

// The refused and rollback words, copied from the word table so a change to
// either side shows here.
const REFUSED_SENTENCE: Record<string, string> = {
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
const ROLLBACK_CAUSE: Record<string, string> = {
  no_device_reached: 'No device opened the new version within 5 minutes.',
  install_failed: 'The deploy did not finish installing.',
  files_not_written: 'The new version could not be installed.',
  restart_failed: 'Tunel did not restart in time.',
  install_interrupted: 'The install stopped before it finished.',
  record_unsaved: 'The install record could not be saved.',
  record_unreadable: 'The install record could not be read.',
};

const refusedLine = (reason?: string, message = 'the updater\'s own words'): string =>
  sentenceOf(draw({ ...CARD, request_id: `refused-${reason ?? 'none'}` },
    { result: result('refused', { request_id: `refused-${reason ?? 'none'}`, message, ...(reason ? { reason } : {}) }) })
    .querySelector('[data-deploy-result]') as HTMLElement)!;

for (const [word, sentence] of Object.entries(REFUSED_SENTENCE)) {
  // Mutation: drop the word from `DEPLOY_REFUSED_SENTENCE`.
  test(`a refusal carrying ${word} reads Not installed. ${sentence}`, () => {
    expect(refusedLine(word)).toBe(`Not installed. ${sentence}`);
  });
}

// Mutation: append the updater's message to the line when no word is known.
test('a refusal with no word reads Not installed.', () => {
  expect(refusedLine()).toBe('Not installed.');
  expect(refusedLine(undefined, '')).toBe('Not installed.');
  expect(refusedLine('a_word_from_a_newer_updater')).toBe('Not installed.');
  expect(refusedLine('constructor')).toBe('Not installed.');
});

const causeOf = (outcome: string, reason?: string): string | null => {
  const id = `cause-${outcome}-${reason ?? 'none'}`;
  const node = draw({ ...CARD, request_id: id },
    { result: result(outcome, { request_id: id, message: 'free text', ...(reason ? { reason } : {}) }) });
  return node.querySelector('[data-deploy-result] [data-deploy-cause]')?.textContent ?? null;
};

for (const [word, cause] of Object.entries(ROLLBACK_CAUSE)) {
  // Mutation: drop the word from `DEPLOY_ROLLBACK_CAUSE`.
  test(`a rollback carrying ${word} reads ${cause}`, () => {
    expect(causeOf('rolled_back', word)).toBe(cause);
    expect(causeOf('rollback_failed', word)).toBe(cause);
  });
}

// Mutation: map `install_failed` to the `files_not_written` sentence.
test('a rollback carrying install_failed from an older updater reads The deploy did not finish installing.', () => {
  expect(causeOf('rolled_back', 'install_failed')).toBe('The deploy did not finish installing.');
});

// Mutation: fall back to the updater's message as the cause line.
test('a rollback with no word has no cause line', () => {
  expect(causeOf('rolled_back')).toBeNull();
  expect(causeOf('rollback_failed', 'a_word_from_a_newer_updater')).toBeNull();
  expect(causeOf('rolled_back', 'constructor')).toBeNull();
  expect(causeOf('refused', 'expired')).toBeNull();
});

// Mutation: draw the raw outcome word in the line.
test('an unknown outcome reads Deploy failed.', () => {
  const banner = draw({ ...CARD, request_id: 'odd' }, { result: result('quarantined', { request_id: 'odd', message: '' }) })
    .querySelector('[data-deploy-result="quarantined"]') as HTMLElement;
  expect(banner.textContent).toContain('Deploy failed.');
  expect(sentenceOf(banner)).toBe('Deploy failed.');
  expect(banner.classList.contains('is-halt')).toBe(true);
});

// Mutation: restore the old placeholder in `claimedBlock`.
test('the card says No summary was given.', () => {
  const bare = draw({ ...CARD, claimed_commit: undefined, claimed_summary: undefined });
  expect(bare.querySelector('[data-deploy-claimed] .unfold-msg')!.textContent).toBe('No summary was given.');
  expect(draw(CARD).querySelector('[data-deploy-claimed] .unfold-msg')!.textContent).toBe(CARD.claimed_summary);
});

// Mutation: draw the claimed commit beside the summary.
test('the claimed commit sits behind the ▸, not in the first reading', () => {
  const card = draw(CARD);
  const facts = card.querySelector('[data-deploy-details] [data-unfold-text]')!.textContent!;
  expect(facts.split('\n')).toContain(CARD.claimed_commit);
  expect(card.querySelector('[data-deploy-details] summary')!.textContent).not.toContain(CARD.claimed_commit!);
});

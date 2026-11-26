// @vitest-environment jsdom
// Deploy approval requires a slide followed by a PIN because it installs
// software with root authority. Check the fields and gesture behavior,
// and preserve the PIN and focus through redraws as for the composer.
import { test, expect, vi, beforeEach } from 'vitest';
import { renderModelList } from '../../src/views/list.js';
import {
  renderDeployCard, renderDeployStatus, REASON_NO_DEVICE_REACHED, REASON_INSTALL_FAILED,
  type DeployCardView, type DeployContext,
} from '../../src/views/deploy.js';
import type { ListView, ModelRow } from '../../src/views/types.js';
import { slide, tapKnob } from '../gesture.js';

const NOW = 1_700_000_000_000;

const h = {
  onOpenModel: vi.fn(), onBack: vi.fn(), onSend: vi.fn(), onStop: vi.fn(),
  onExpandGap: vi.fn(), onSetNotify: vi.fn(),
  onOpenBrowser: vi.fn(), onBrowse: vi.fn(), onLaunch: vi.fn(), onCloseBrowser: vi.fn(), onResume: vi.fn(),
  onToggleEdit: vi.fn(), onConfirmForget: vi.fn(), onForget: vi.fn(), onApproval: vi.fn(),
  onDraftChanged: vi.fn(), onDeployApprove: vi.fn(),
};
beforeEach(() => { for (const f of Object.values(h)) (f as ReturnType<typeof vi.fn>).mockClear(); });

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
  short_hash: 'a1b2c3d',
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

function renderWith(root: HTMLElement, over: Partial<Parameters<typeof renderModelList>[8]> = {}, now = NOW): void {
  renderModelList(root, rows, 'live', h, undefined, undefined, now, listView(),
    { card: CARD, ...over });
}

// Keep the deploy card before session rows and retain its full hash, serial
// and summary. Mutation: append the card after the rows.
// The `[data-deploy-request]` node then follows `.row`, failing the ordering assertion.
test('the deploy card sits above the session rows and shows the non-negotiable fields', () => {
  const root = document.createElement('div');
  renderWith(root);

  const card = root.querySelector('[data-deploy-request="req-1"]') as HTMLElement;
  expect(card).toBeTruthy();
  const firstRow = root.querySelector('.row') as HTMLElement;
  expect(firstRow).toBeTruthy();
  expect(card.compareDocumentPosition(firstRow) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();

  // The full hash identifies the quarantined bundle for comparison with desk logs.
  expect(card.querySelector('[data-deploy-hash-full]')!.textContent).toBe(CARD.bundle_sha256);
  expect(card.querySelector('[data-deploy-hash-short]')!.textContent).toBe(CARD.short_hash);
  expect(card.querySelector('[data-deploy-serial-value]')!.textContent).toBe('7');

  expect(card.querySelector('[data-deploy-unverified]')).toBeNull();
  expect(card.textContent).not.toContain('Claimed by the stager');
  expect(card.querySelector('[data-deploy-claimed-summary]')!.textContent).toBe(CARD.claimed_summary);
});

const WORDS = {
  rollback: 'Restarts Tunel. If no device reconnects to the new build within 5 minutes, the previous build is restored.',
  none: 'Restarts Tunel. No automatic rollback on this server.',
  checking: 'Checking the new build…',
  installed: 'Update installed.',
  plain: 'Update rolled back. The previous build is restored.',
  failed: 'Rollback failed. The previous build could not be restored.',
  lastFailed: 'The last rollback failed.',
};

const draw = (card: DeployCardView, ctx: Partial<DeployContext> = {}): HTMLElement =>
  renderDeployCard(card, h, { now: NOW, previous: null, ...ctx });

// The inventory reports deploy targets and their total size, never a file count.
// Mutation: exchange the serial and summary rows.
test('the card reads in order: summary, count and size, serial, consequence', () => {
  const card = draw({ ...CARD, watchdog: true });
  const order = ['[data-deploy-claimed-summary]', '[data-deploy-inventory]', '[data-deploy-serial-value]',
    '[data-deploy-consequence]'];
  const nodes = order.map((sel) => card.querySelector(sel) as HTMLElement);
  nodes.forEach((n, i) => expect(n, order[i]).toBeTruthy());
  for (let i = 1; i < nodes.length; i += 1) {
    expect(nodes[i - 1]!.compareDocumentPosition(nodes[i]!) & Node.DOCUMENT_POSITION_FOLLOWING, order[i]).toBeTruthy();
  }
  expect(nodes[1]!.textContent).toBe('2 targets · 5.4 MB');
  expect(nodes[1]!.textContent).not.toMatch(/files/);
});

// Mutation: ignore `watchdog` and always print one consequence sentence.
test('the consequence line follows the watchdog flag, with the spec sentences', () => {
  expect(draw({ ...CARD, watchdog: true }).querySelector('[data-deploy-consequence]')!.textContent).toBe(WORDS.rollback);
  expect(draw(CARD).querySelector('[data-deploy-consequence]')!.textContent).toBe(WORDS.none);
  expect(draw({ ...CARD, watchdog: false }).querySelector('[data-deploy-consequence]')!.textContent).toBe(WORDS.none);
});

// Mutation: draw the hash outside the disclosure or open it by default.
test('hash, targets, staged time and provenance sit under a closed Technical details', () => {
  const card = draw(CARD);
  const details = card.querySelector('details[data-deploy-details]') as HTMLDetailsElement;
  expect(details).toBeTruthy();
  expect(details.open).toBe(false);
  expect(details.querySelector('summary')!.textContent).toBe('Technical details');
  for (const sel of ['[data-deploy-hash-full]', '[data-deploy-target]', '[data-deploy-staged]', '[data-deploy-provenance]']) {
    expect(details.querySelector(sel), sel).toBeTruthy();
  }
  expect(details.querySelector('[data-deploy-hash-full]')!.textContent).toBe(CARD.bundle_sha256);
  for (const sel of ['[data-deploy-hash-full]', '[data-deploy-target]', '[data-deploy-provenance]']) {
    for (const n of Array.from(card.querySelectorAll(sel))) expect(details.contains(n), sel).toBe(true);
  }
});

// Mutation: rebuild on a clock update or include disclosure state in the key.
test('a redraw keeps an opened disclosure and the typed PIN', () => {
  const first = draw(CARD);
  (first.querySelector('details') as HTMLDetailsElement).open = true;
  slide(first.querySelector('[data-deploy-slide]') as HTMLElement);
  const pin = first.querySelector('[data-deploy-pin]') as HTMLInputElement;
  pin.value = '12';
  pin.dispatchEvent(new Event('input'));
  const second = draw(CARD, { previous: first, now: NOW + 9_000 });
  expect(second).toBe(first);
  expect((second.querySelector('details') as HTMLDetailsElement).open).toBe(true);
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
test('awaiting_commit is "Checking the new build…", pending, never red, no ×', () => {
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
test('an approved watchdog card says "Checking the new build…" until a result, with no control armed', () => {
  const root = document.createElement('div');
  renderWith(root, { card: { ...CARD, watchdog: true }, checking: true });
  expect(root.querySelector('[data-deploy-approve-section]')).toBeNull();
  expect(root.querySelector('[data-deploy-slide]')).toBeNull();
  expect(root.querySelector('[data-deploy-pin]')).toBeNull();
  const line = root.querySelector('[data-deploy-checking]') as HTMLElement;
  expect(line.textContent).toBe(WORDS.checking);
  expect(line.classList.contains('is-pending')).toBe(true);
  expect(line.querySelector('[data-dismiss]')).toBeNull();
  // An updater result takes precedence over the local checking flag.
  const settled = draw({ ...CARD, watchdog: true }, { checking: true, result: result('awaiting_commit') });
  expect(settled.querySelector('[data-deploy-checking]')).toBeNull();
  expect(settled.querySelector('[data-deploy-result="awaiting_commit"]')!.textContent).toBe(WORDS.checking);
  const checkingNode = draw({ ...CARD, watchdog: true }, { checking: true });
  const back = draw({ ...CARD, watchdog: true }, { checking: false, previous: checkingNode });
  expect(back.querySelector('[data-deploy-slide]')).toBeTruthy();
});

test('installed draws "Update installed", green, no ×', () => {
  const banner = draw(CARD, { result: result('installed') }).querySelector('[data-deploy-result]') as HTMLElement;
  expect(banner.textContent).toBe(WORDS.installed);
  expect(banner.classList.contains('is-ok')).toBe(true);
  expect(banner.querySelector('[data-dismiss]')).toBeNull();
});

// Mutation: vary the rollback sentence by the no-device reason.
test('rolled_back draws one sentence whatever the reason', () => {
  const said = (reason?: string) => draw(CARD, { result: result('rolled_back', reason === undefined ? {} : { reason }) })
    .querySelector('[data-deploy-result]')!.textContent;
  expect(REASON_NO_DEVICE_REACHED).toBe('no_device_reached');
  expect(REASON_INSTALL_FAILED).toBe('install_failed');
  expect(said(REASON_NO_DEVICE_REACHED)).toBe(WORDS.plain);
  expect(said(REASON_INSTALL_FAILED)).toBe(WORDS.plain);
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
  const line = renderDeployStatus(result('rolled_back', { reason: REASON_NO_DEVICE_REACHED }))!;
  expect(line.querySelector('[data-deploy-result="rolled_back"]')!.textContent).toBe(WORDS.plain);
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

// Keep a placeholder when the card has neither a claimed commit nor summary.
// Mutation: omit the no-summary placeholder in `claimedBlock`.
// The block would then have no text at all, and the first assertion fails.
test('a card with no claimed commit or summary still says so, empty', () => {
  const root = document.createElement('div');
  const bare: DeployCardView = { ...CARD, claimed_commit: undefined, claimed_summary: undefined };
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW, listView(), { card: bare });

  const claimed = root.querySelector('[data-deploy-claimed]') as HTMLElement;
  expect(claimed.textContent).toMatch(/no commit or summary/i);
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

// Strip non-digits on input, before submission.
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
  expect(banner.textContent).toBe('Update installed.');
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
  expect(banner.textContent).toMatch(/quarantined/);
  expect(banner.textContent).toMatch(/held for review/);
});

// Deploys require no running resident. Append the card before
// `renderModelList` returns early for an empty session list.
// Mutation: move card rendering below that early return.
// An empty server never displays the card, failing the first presence assertion.
test('the deploy card still shows on an otherwise empty session list', () => {
  const root = document.createElement('div');
  renderModelList(root, [], 'live', h, undefined, undefined, NOW, listView(), { card: CARD });
  expect(root.querySelector('[data-deploy-request="req-1"]')).toBeTruthy();
  expect(root.querySelector('.empty')).toBeTruthy();
});

test('renderDeployCard returns the previous node unchanged when the key matches', () => {
  const ctx1: DeployContext = { now: NOW, previous: null };
  const first = renderDeployCard(CARD, h, ctx1);
  const ctx2: DeployContext = { now: NOW + 1_000, previous: first };
  const second = renderDeployCard(CARD, h, ctx2);
  expect(second).toBe(first);
});

// Red deploy outcomes need the common 44px dismiss control. Successful
// installs and refusals have none. Dismissal must persist through card reuse
// and stay scoped to its request.
test('a red deploy outcome can be put away; green and grey ones have no ×', () => {
  const card = (result: { outcome: string; message: string }, previous: HTMLElement | null = null, c = CARD) =>
    renderDeployCard(c, h, { result: { request_id: c.request_id, serial: c.serial, ...result }, now: NOW, previous });
  expect(card({ outcome: 'installed', message: '' }).querySelector('[data-dismiss]')).toBeNull();
  const refused = card({ outcome: 'refused', message: '' });
  expect(refused.querySelector('[data-dismiss]')).toBeNull();
  expect(refused.querySelector('[data-deploy-result]')?.textContent).toBe('Refused.');
  // Append the updater's refusal reason directly to the refusal sentence.
  // Mutation: insert the extra no-change sentence into `SENTENCE.refused`.
  const untrusted = card({ outcome: 'refused', message: "This device's deploy key is not trusted." }, null,
    { ...CARD, request_id: 'r-untrusted' });
  expect(untrusted.querySelector('[data-deploy-result]')?.textContent)
    .toBe("Refused. This device's deploy key is not trusted.");

  const rolled = card({ outcome: 'rolled_back', message: '' });
  (rolled.querySelector('[data-deploy-result] [data-dismiss]') as HTMLElement).click();
  expect(rolled.querySelector('[data-deploy-result]')).toBeNull();
  // Dismissal must apply to a rebuilt card as well as a reused one.
  expect(card({ outcome: 'rolled_back', message: '' }, rolled).querySelector('[data-deploy-result]')).toBeNull();
  expect(card({ outcome: 'rolled_back', message: '' }).querySelector('[data-deploy-result]')).toBeNull();
  const next = { ...CARD, request_id: 'req-2' };
  expect(card({ outcome: 'rolled_back', message: '' }, null, next).querySelector('[data-deploy-result]')).not.toBeNull();
  // Unknown outcomes must identify the failure word without attributing it
  // to the server in on-screen text.
  expect(card({ outcome: 'quarantined', message: '' }, null, { ...CARD, request_id: 'req-3' })
    .querySelector('[data-deploy-result]')?.textContent).toBe('Failed (quarantined).');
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

// Mutation: combine the updater message with the sentence or omit it.
test('the updater\'s message sits beneath the exact sentence for rolled_back and rollback_failed', () => {
  for (const [outcome, sentence] of [['rolled_back', WORDS.plain], ['rollback_failed', WORDS.failed]] as const) {
    const node = draw({ ...CARD, request_id: `cause-${outcome}` },
      { result: result(outcome, { request_id: `cause-${outcome}`, message: 'tunneld did not answer in time' }) });
    const banner = node.querySelector('[data-deploy-result]') as HTMLElement;
    const main = banner.querySelector('.s-main') as HTMLElement;
    const cause = banner.querySelector('[data-deploy-cause]') as HTMLElement;
    expect(cause.textContent, outcome).toBe('tunneld did not answer in time');
    expect(main.firstChild!.textContent, outcome).toBe(sentence);
    expect(Array.from(main.childNodes).indexOf(cause), outcome).toBeGreaterThan(0);
  }
  expect(draw(CARD, { result: result('installed', { message: 'x' }) }).querySelector('[data-deploy-cause]')).toBeNull();
});

// Mutation: place the commit outside Technical details.
test('the claimed commit sits under Technical details, not in the first reading', () => {
  const card = draw(CARD);
  const commit = card.querySelector('[data-deploy-claimed-commit]') as HTMLElement;
  expect(commit.textContent).toBe(CARD.claimed_commit);
  expect(card.querySelector('[data-deploy-details]')!.contains(commit)).toBe(true);
  expect(card.querySelector('[data-deploy-claimed]')!.textContent).not.toContain(CARD.claimed_commit!);
});

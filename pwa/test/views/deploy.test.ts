// @vitest-environment jsdom
//
// The deploy card: the highest-consequence tap in the app, and the one place
// this codebase has deliberately built a slide followed by a PIN instead of
// a tap. What has to be shown here is not that the card exists but that its
// non-negotiable fields are legible, that the gesture really is slide-then-
// PIN (a tap alone does nothing), and that the PIN slot survives a redraw the
// way `keyboard.test.ts` already proves the composer does — the same defect
// class, on a control where losing it is worse than losing a half-typed
// chat message.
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

// Property: the card is drawn as a block above the session rows, and its
// three non-negotiable fields (the full hash, the serial, and the
// claimed-vs-unverified marker) are present and legible. Mutation: render the
// overlay after the rows instead of before — `data-deploy-request` would then
// follow `.row` in document order and the ordering assertion below fails.
test('the deploy card sits above the session rows and shows the non-negotiable fields', () => {
  const root = document.createElement('div');
  renderWith(root);

  const card = root.querySelector('[data-deploy-request="req-1"]') as HTMLElement;
  expect(card).toBeTruthy();
  const firstRow = root.querySelector('.row') as HTMLElement;
  expect(firstRow).toBeTruthy();
  // DOCUMENT_POSITION_FOLLOWING: the row comes after the card in the tree.
  expect(card.compareDocumentPosition(firstRow) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();

  // The full hash, not just the short one — this is the fact quarantine
  // itself measured, and the one the desk can later match a log against.
  expect(card.querySelector('[data-deploy-hash-full]')!.textContent).toBe(CARD.bundle_sha256);
  expect(card.querySelector('[data-deploy-hash-short]')!.textContent).toBe(CARD.short_hash);
  expect(card.querySelector('[data-deploy-serial-value]')!.textContent).toBe('7');

  // The summary shows plainly, with no label saying it is claimed or unverified.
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

// The card's first reading, in order: claimed summary; target count and total
// size (never "files"); serial; the consequence line.
// Mutation: swap the serial row and the summary in `renderDeployCard`.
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

// Mutation: ignore `watchdog` and always print one of the two sentences.
test('the consequence line follows the watchdog flag, with the spec sentences', () => {
  expect(draw({ ...CARD, watchdog: true }).querySelector('[data-deploy-consequence]')!.textContent).toBe(WORDS.rollback);
  expect(draw(CARD).querySelector('[data-deploy-consequence]')!.textContent).toBe(WORDS.none);
  expect(draw({ ...CARD, watchdog: false }).querySelector('[data-deploy-consequence]')!.textContent).toBe(WORDS.none);
});

// Mutation: draw the hash outside the disclosure, or open it by default.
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
  // And nothing of the audit facts leaks outside it.
  for (const sel of ['[data-deploy-hash-full]', '[data-deploy-target]', '[data-deploy-provenance]']) {
    for (const n of Array.from(card.querySelectorAll(sel))) expect(details.contains(n), sel).toBe(true);
  }
});

// Mutation: rebuild the card when only the clock moved, or put the open state
// of the disclosure in the key.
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

// Mutation: ignore `previous_rollback_failed` in the card.
test('after a failed rollback the card leads with one plain line and keeps the ordinary slide', () => {
  const card = draw({ ...CARD, watchdog: true, previous_rollback_failed: true });
  const lead = card.querySelector('[data-deploy-rollback-warning]') as HTMLElement;
  expect(lead.textContent).toBe(WORDS.lastFailed);
  expect(lead.querySelector('[data-dismiss]')).toBeNull();
  expect(card.firstElementChild!.contains(lead) || card.firstElementChild === lead).toBe(true);
  expect(card.querySelector('[data-deploy-slide]')!.textContent).toContain('Slide to approve');
  // Nothing else is added: no extra line about what is running now.
  expect(card.textContent).not.toContain('whatever is running');
  expect(card.textContent).not.toContain('Install over');
});

const result = (outcome: string, extra: Record<string, unknown> = {}) =>
  ({ request_id: 'req-1', serial: 7, outcome, message: '', ...extra });

// Mutation: send awaiting_commit down the unknown-word branch.
test('awaiting_commit is "Checking the new build…", pending, never red, no ×', () => {
  const banner = draw(CARD, { result: result('awaiting_commit') }).querySelector('[data-deploy-result]') as HTMLElement;
  expect(banner.textContent).toBe(WORDS.checking);
  expect(banner.classList.contains('is-pending')).toBe(true);
  expect(banner.classList.contains('is-halt')).toBe(false);
  expect(banner.querySelector('[data-dismiss]')).toBeNull();
});

// Property: between this device's approval and the updater's first word, a
// watchdog card shows "Checking the new build…" in the pending tone, with the
// slide and PIN gone, and a later redraw that is no longer checking brings
// the control back (a fresh node, not the checking one). Mutation: drop the
// `ctx.checking` branch in `renderDeployCard` — the approve section is drawn
// and the first expectation fails. Mutation: leave `checking` out of
// `deployCardKey` — the checking node is reused and the last one fails.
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
  // A result wins over the local hold.
  const settled = draw({ ...CARD, watchdog: true }, { checking: true, result: result('awaiting_commit') });
  expect(settled.querySelector('[data-deploy-checking]')).toBeNull();
  expect(settled.querySelector('[data-deploy-result="awaiting_commit"]')!.textContent).toBe(WORDS.checking);
  // Not checking: the control is back.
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

// Mutation: bring back a per-reason sentence for the no-device reason.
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

// The warning rides a different deploy's result: a clean rollback must not
// hide it. Mutation: key the warning on the outcome instead of the flag.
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

// Mutation: have the status line return null when there is no card.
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

// Property: a card whose claims are absent still shows its block with the
// placeholder, and carries no unverified label. Mutation: drop the no-summary
// placeholder in `claimedBlock` — the block would then have no text at all,
// and the first assertion fails.
test('a card with no claimed commit or summary still says so, empty', () => {
  const root = document.createElement('div');
  const bare: DeployCardView = { ...CARD, claimed_commit: undefined, claimed_summary: undefined };
  renderModelList(root, rows, 'live', h, undefined, undefined, NOW, listView(), { card: bare });

  const claimed = root.querySelector('[data-deploy-claimed]') as HTMLElement;
  expect(claimed.textContent).toMatch(/no commit or summary/i);
  expect(root.querySelector('[data-deploy-unverified]')).toBeNull();
});

// Property: a tap — press and release with no travel — does nothing. Only a
// real slide arms the PIN step. Mutation: delete `SLIDE_THRESHOLD`'s check in
// `slider.ts` (already pinned in `slider.test.ts`); here the observable
// consequence is that the PIN field would come enabled from a bare tap and
// `onDeployApprove` would be reachable without ever sliding.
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

// Property: the full flow — a real slide (jsdom has no pointer capture, so
// `slide()` from `gesture.ts` necessarily drives the document-fallback path;
// see `pointer.ts`'s own note on why that is the only path this harness can
// exercise), then digits typed into the PIN field, then the confirm button —
// calls `onDeployApprove` with exactly the request id and the typed PIN.
// Mutation: swap `card.request_id` for `card.serial` in the submit handler —
// the assertion on the first argument fails.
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

// Property: digits only. A non-digit typed into the PIN field is stripped as
// it lands, not merely refused at submit time. Mutation: delete the
// `.replace(/[^0-9]/g, '')` in the field's `input` listener — the field would
// then hold the letters and the assertion fails.
test('the PIN field strips anything that is not a digit as it is typed', () => {
  const root = document.createElement('div');
  renderWith(root);
  slide(root.querySelector('[data-deploy-slide]') as HTMLElement);

  const pin = root.querySelector('[data-deploy-pin]') as HTMLInputElement;
  pin.value = '12ab34';
  pin.dispatchEvent(new Event('input'));
  expect(pin.value).toBe('1234');
});

// Property: the PIN slot is not rebuilt on a redraw that names the same
// card — the value typed so far, and the focus, both survive, exactly the
// property `keyboard.test.ts` already holds the composer to. Mutation: as
// the brief names it — always take the "build fresh" branch in
// `renderDeployCard` instead of reusing `ctx.previous` when the key matches.
// Demonstrated below by actually reverting the reuse check and watching the
// second and third assertions fail.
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

  // An unrelated redraw — the activity map ticking over with nothing about
  // this card changed, which happens every few seconds in the real app.
  renderWith(root, {}, NOW + 5_000);

  const after = root.querySelector('[data-deploy-pin]') as HTMLInputElement;
  expect(after).toBe(pin);                        // the same node, not a replacement
  expect(after.value).toBe('99');
  expect(document.activeElement).toBe(after);      // on iOS, losing this dismisses the keyboard
  // The volatile bit — the countdown — still moved, so this is reuse of the
  // slot, not staleness of the whole card.
  const expires = root.querySelector('[data-deploy-expires]')!.textContent;
  expect(expires).toContain('14m');

  root.remove();
});

// The mutation named in the brief and in the test above, actually run and
// watched to fail, then reverted — not just asserted about in a comment.
// `list.ts` decides `reuseDeploy` by checking whether `renderDeployCard`
// handed back `previousDeploy` by identity — forcing that flag to `false`
// (`const reuseDeploy = false && ...`) makes the screen always take the
// "wipe every child, including the deploy card" branch: the naive
// `root.replaceChildren()` this whole slot exists to avoid. Run against the
// test above, `document.activeElement).toBe(after)` failed: the node
// survives the detach with its value untouched (nothing rebuilt it), but its
// focus is gone the instant it briefly left the document — exactly the iOS
// keyboard-dismiss defect this slot exists to prevent. Reverted before
// committing.
//
// An earlier attempt at this same mutation went through a *second*,
// independently recomputed key check in `list.ts` (rather than reading the
// answer off `renderDeployCard`'s own return value) and did not reproduce
// the defect at all: `list.ts` believed reuse was happening and left the old
// node untouched while `renderDeployCard` quietly built an orphaned
// replacement nobody appended — so the stale node sat there, never touched,
// and the test passed for the wrong reason. That is why `reuseDeploy` is
// computed exactly once, by identity, rather than by two copies of the same
// key logic that have to be kept in sync by hand.

// Property: a PIN this device already tried and got wrong is reported back —
// not as a server refusal (nothing has left this device when this happens),
// but as a re-render carrying `pinError`. The field stays armed and keeps
// what was typed, so trying again does not mean sliding a second time.
// Mutation: read `ctx.result` instead of `ctx.pinError` in `applyContext` —
// the error line would then never show and the first assertion fails.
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

// Property: while a submitted PIN is being unwrapped, the submit control
// disables and a "checking" line shows — the Argon2id unwrap this gates is
// real, measurable latency, not something that should read as a frozen
// button. Mutation: drop `Boolean(ctx.verifying)` from `submit.disabled`'s
// formula in `applyContext` — the button would stay tappable mid-check and
// the second assertion fails.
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
  expect(pinAfter.value).toBe('1357');   // still not lost
});

// Property: once a result has settled, the slide-and-PIN control is gone —
// there is nothing left to decide — and the outcome is shown as plain text.
// Mutation: keep rendering `approveSection` even when `ctx.result` is set —
// `data-deploy-approve-section` would then still be present and the second
// assertion fails.
test('a settled result replaces the approve control with the outcome', () => {
  const root = document.createElement('div');
  renderWith(root, { result: { request_id: 'req-1', serial: 7, outcome: 'installed', message: '' } });

  const banner = root.querySelector('[data-deploy-result="installed"]') as HTMLElement;
  expect(banner).toBeTruthy();
  expect(banner.textContent).toBe('Update installed.');
  expect(root.querySelector('[data-deploy-approve-section]')).toBeNull();
  expect(root.querySelector('[data-deploy-slide]')).toBeNull();
});

// Property: an outcome word this build does not recognise is still shown,
// not silently dropped — the same forward-compatibility stance
// `parseDeployResult` itself documents. Mutation: fall through to `undefined`
// instead of the `Failed (word).` sentence in `resultSentence` — the banner's
// text would then read "undefined" or throw.
test('an outcome word this build does not know still renders something legible', () => {
  const root = document.createElement('div');
  renderWith(root, { result: { request_id: 'req-1', serial: 7, outcome: 'quarantined', message: 'held for review' } });
  const banner = root.querySelector('[data-deploy-result="quarantined"]') as HTMLElement;
  expect(banner.textContent).toMatch(/quarantined/);
  expect(banner.textContent).toMatch(/held for review/);
});

// Property: an empty session list takes a distinct early-return branch in
// `renderModelList` (the "No sessions yet" screen). The deploy card is
// appended before that branch is reached, so it must still show even when
// there is nothing else on the screen at all — a deploy does not require a
// resident to be running. Mutation: move the deploy-card block below the
// `if (models.length === 0) { ...; return; }` check — the card would then
// never appear on an empty server and this test's first assertion fails.
test('the deploy card still shows on an otherwise empty session list', () => {
  const root = document.createElement('div');
  renderModelList(root, [], 'live', h, undefined, undefined, NOW, listView(), { card: CARD });
  expect(root.querySelector('[data-deploy-request="req-1"]')).toBeTruthy();
  expect(root.querySelector('.empty')).toBeTruthy();
});

// Property: `renderDeployCard` itself (not only through `renderModelList`) is
// the exported building block the brief names, and it takes `ctx.previous`
// exactly the way described above.
test('renderDeployCard returns the previous node unchanged when the key matches', () => {
  const ctx1: DeployContext = { now: NOW, previous: null };
  const first = renderDeployCard(CARD, h, ctx1);
  const ctx2: DeployContext = { now: NOW + 1_000, previous: first };
  const second = renderDeployCard(CARD, h, ctx2);
  expect(second).toBe(first);
});

// The operator's (a): a red outcome carries the 44px ×. A green install and a
// grey refusal carry none. The card is reused while its key holds, so a line
// put away stays away on the next frame; another request is another line.
test('a red deploy outcome can be put away; green and grey ones have no ×', () => {
  const card = (result: { outcome: string; message: string }, previous: HTMLElement | null = null, c = CARD) =>
    renderDeployCard(c, h, { result: { request_id: c.request_id, serial: c.serial, ...result }, now: NOW, previous });
  expect(card({ outcome: 'installed', message: '' }).querySelector('[data-dismiss]')).toBeNull();
  const refused = card({ outcome: 'refused', message: '' });
  expect(refused.querySelector('[data-dismiss]')).toBeNull();
  expect(refused.querySelector('[data-deploy-result]')?.textContent).toBe('Refused.');
  // U1: "Refused." then the updater's own message, and nothing between.
  // Mutation: put "Nothing was changed." back in `SENTENCE.refused`.
  const untrusted = card({ outcome: 'refused', message: "This device's deploy key is not trusted." }, null,
    { ...CARD, request_id: 'r-untrusted' });
  expect(untrusted.querySelector('[data-deploy-result]')?.textContent)
    .toBe("Refused. This device's deploy key is not trusted.");

  const rolled = card({ outcome: 'rolled_back', message: '' });
  (rolled.querySelector('[data-deploy-result] [data-dismiss]') as HTMLElement).click();
  expect(rolled.querySelector('[data-deploy-result]')).toBeNull();
  // The next frame reuses the card, and a fresh build of it draws nothing.
  expect(card({ outcome: 'rolled_back', message: '' }, rolled).querySelector('[data-deploy-result]')).toBeNull();
  expect(card({ outcome: 'rolled_back', message: '' }).querySelector('[data-deploy-result]')).toBeNull();
  const next = { ...CARD, request_id: 'req-2' };
  expect(card({ outcome: 'rolled_back', message: '' }, null, next).querySelector('[data-deploy-result]')).not.toBeNull();
  // An outcome word this build does not know is a failure named, not a server quoted.
  expect(card({ outcome: 'quarantined', message: '' }, null, { ...CARD, request_id: 'req-3' })
    .querySelector('[data-deploy-result]')?.textContent).toBe('Failed (quarantined).');
});

const WARN = '[data-deploy-rollback-warning]';

// Exactly one failure warning in every combination. Mutation: drop the
// `cardLeadsWithWarning` guard in `resultLines` and the awaiting case draws two.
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

// Mutation: put the message inside the sentence, or drop it for these outcomes.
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
  // Absent for the outcomes whose sentence is the whole account.
  expect(draw(CARD, { result: result('installed', { message: 'x' }) }).querySelector('[data-deploy-cause]')).toBeNull();
});

// Mutation: leave the commit in the claimed block.
test('the claimed commit sits under Technical details, not in the first reading', () => {
  const card = draw(CARD);
  const commit = card.querySelector('[data-deploy-claimed-commit]') as HTMLElement;
  expect(commit.textContent).toBe(CARD.claimed_commit);
  expect(card.querySelector('[data-deploy-details]')!.contains(commit)).toBe(true);
  expect(card.querySelector('[data-deploy-claimed]')!.textContent).not.toContain(CARD.claimed_commit!);
});

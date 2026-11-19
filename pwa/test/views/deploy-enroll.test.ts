// @vitest-environment jsdom
//
// The masthead's enrolment control: the one thing on a phone that can start
// the key ceremony a staged build's approve card depends on. What has to be
// shown here is not that the control exists but that its two-PIN guard
// actually blocks a mismatch, that busy/error/fingerprint states really
// change what is on screen, and that a half-typed PIN and its focus survive
// a redraw the same way `test/views/deploy.test.ts` holds the deploy card's
// PIN field to.
import { test, expect, vi, beforeEach } from 'vitest';
import { renderSettings } from '../../src/views/settings.js';
import { renderDeployEnrollControl, type DeployEnrollView } from '../../src/views/deploy-enroll.js';
import type { ListView, ModelRow } from '../../src/views/types.js';
import { KEY_NOT_CREATED } from '../../src/model/deploy.js';

const NOW = 1_700_000_000_000;

const h = {
  onOpenModel: vi.fn(), onBack: vi.fn(), onSend: vi.fn(), onStop: vi.fn(),
  onExpandGap: vi.fn(), onSetNotify: vi.fn(),
  onOpenBrowser: vi.fn(), onBrowse: vi.fn(), onLaunch: vi.fn(), onCloseBrowser: vi.fn(), onResume: vi.fn(),
  onToggleEdit: vi.fn(), onConfirmForget: vi.fn(), onForget: vi.fn(), onApproval: vi.fn(),
  onDraftChanged: vi.fn(), onDeployApprove: vi.fn(), onDeployEnroll: vi.fn(),
  onDeployResend: vi.fn(), onDeployKeyDone: vi.fn(),
};
beforeEach(() => { for (const f of Object.values(h)) (f as ReturnType<typeof vi.fn>).mockClear(); });

const listView = (over: Partial<ListView> = {}): ListView =>
  ({ editing: false, confirming: null, notify: new Set(), ...over });

const rows: ModelRow[] = [
  { id: 'tunel-2f3a', state: 'running', last_activity: NOW - 8_000,
    dir: '/home/op/Programs/my_projects/tunel', created_at: NOW - 3_600_000,
    harness: 'claude-code' },
];

const ctx = (over: Partial<DeployEnrollView> = {}): DeployEnrollView =>
  ({ hasKey: false, busy: false, progress: null, error: null, fingerprint: null, ...over });

/** The enrolment control lives on the settings screen now, not in the session
 *  list's masthead. These tests follow it: what they are about — that the
 *  control survives a redraw with what the operator is typing intact — is a
 *  property of whichever screen carries it, and the screen changed. */
function renderWith(root: HTMLElement, over: Partial<DeployEnrollView> = {}, _now = NOW): void {
  renderSettings(root, { buildId: '0.1.0+build-abc123', server: '10.7.0.1:8443', deployEnroll: ctx(over), display: { formatMessages: true, thinkingAnimation: true } }, h);
}

function open(root: HTMLElement): void {
  (root.querySelector('[data-deploy-enroll-toggle]') as HTMLButtonElement).click();
}

// The button says what tapping it does, in the approved words (K7, K8).
// Mutation: read `ctx.busy` instead of `ctx.hasKey` for the label; the second
// assertion fails.
test('the button reads Set up deploy key without a key and Replace key with one', () => {
  const root = document.createElement('div');
  renderWith(root, { hasKey: false });
  expect(root.querySelector('[data-deploy-enroll-toggle]')!.textContent).toBe('Set up deploy key');
  renderWith(root, { hasKey: true });
  expect(root.querySelector('[data-deploy-enroll-toggle]')!.textContent).toBe('Replace key');
});

// K1, every string exactly. The replacing warning is gone: it is not in the
// approved wording.
test('the PIN form says K1 in the approved words', () => {
  const root = document.createElement('div');
  renderWith(root, { hasKey: true });
  open(root);
  expect(root.querySelector('[data-deploy-enroll-warn]')).toBeNull();
  const form = root.querySelector('[data-deploy-enroll-form]') as HTMLElement;
  expect(form.hidden).toBe(false);
  expect(form.querySelector('.deployenroll-intro')!.textContent)
    .toBe('Choose a PIN of at least 4 digits. Forgetting the PIN requires setting up a new key.');
  expect((root.querySelector('[data-deploy-enroll-pin]') as HTMLInputElement).placeholder).toBe('Choose a PIN');
  expect((root.querySelector('[data-deploy-enroll-pin2]') as HTMLInputElement).placeholder).toBe('Enter it again');
  expect(root.querySelector('[data-deploy-enroll-submit]')!.textContent).toBe('Create key');
  expect(root.querySelector('[data-deploy-enroll-mismatch]')!.textContent).toBe('The two PINs differ.');
});

// Property: digits only, stripped as they land — the same rule the deploy
// card's own PIN field enforces, for the same reason (`deploy-identity.ts`'s
// PIN-is-digits comment). Mutation: delete the `.replace(/[^0-9]/g, '')` —
// the field would then hold the letters and the assertion fails.
test('the PIN fields strip anything that is not a digit as it is typed', () => {
  const root = document.createElement('div');
  renderWith(root);
  open(root);
  const pin1 = root.querySelector('[data-deploy-enroll-pin]') as HTMLInputElement;
  pin1.value = '12ab34';
  pin1.dispatchEvent(new Event('input'));
  expect(pin1.value).toBe('1234');
});

// Property: a PIN typed once and confirmed differently is refused locally —
// nothing is generated, wrapped, or sent — because a mismatched PIN here
// means a key nobody can ever unwrap again. Mutation: drop the
// `pin1.value !== pin2.value` check in the submit handler — `onDeployEnroll`
// would then fire with the first entry regardless of the second, and the
// second assertion fails.
// Property: a PIN shorter than the chosen minimum cannot be submitted at
// all — this is the flow where the PIN is *chosen*, not merely re-entered
// to unwrap an existing key, so a one-digit choice here would wrap a
// deploy key that offline brute force could recover trivially, forever.
// Mutation: drop the `MIN_PIN_LENGTH` half of `refreshSubmit`'s formula,
// leaving only `length === 0` (the deploy card's own PIN field's rule,
// which is the wrong precedent to copy here — see `MIN_PIN_LENGTH`'s own
// comment) — the submit button would then enable on a single digit and
// the assertion fails.
test('a PIN shorter than the minimum leaves the submit control disabled', () => {
  const root = document.createElement('div');
  renderWith(root);
  open(root);
  const pin1 = root.querySelector('[data-deploy-enroll-pin]') as HTMLInputElement;
  const pin2 = root.querySelector('[data-deploy-enroll-pin2]') as HTMLInputElement;
  pin1.value = '12'; pin1.dispatchEvent(new Event('input'));
  pin2.value = '12'; pin2.dispatchEvent(new Event('input'));

  const submit = root.querySelector('[data-deploy-enroll-submit]') as HTMLButtonElement;
  expect(submit.disabled).toBe(true);
  submit.click();
  expect(h.onDeployEnroll).not.toHaveBeenCalled();
});

test('a PIN and its mismatched confirmation are refused before anything is generated', () => {
  const root = document.createElement('div');
  renderWith(root);
  open(root);
  const pin1 = root.querySelector('[data-deploy-enroll-pin]') as HTMLInputElement;
  const pin2 = root.querySelector('[data-deploy-enroll-pin2]') as HTMLInputElement;
  pin1.value = '1234'; pin1.dispatchEvent(new Event('input'));
  pin2.value = '4321'; pin2.dispatchEvent(new Event('input'));
  (root.querySelector('[data-deploy-enroll-submit]') as HTMLButtonElement).click();

  expect(h.onDeployEnroll).not.toHaveBeenCalled();
  expect((root.querySelector('[data-deploy-enroll-mismatch]') as HTMLElement).hidden).toBe(false);
});

// Property: two matching entries call `onDeployEnroll` with exactly the
// typed PIN, and the fields are cleared immediately after handoff — a
// submitted PIN has no business sitting in the DOM once it has been passed
// on. Mutation: pass `pin2.value` instead of `pin1.value` (both are equal
// here, so this only catches a swap the other assertions cannot) — a
// separate mutation, dropping the post-submit clear, is what the second
// assertion pins.
test('matching PINs call onDeployEnroll with the typed PIN and clear the fields', () => {
  const root = document.createElement('div');
  renderWith(root);
  open(root);
  const pin1 = root.querySelector('[data-deploy-enroll-pin]') as HTMLInputElement;
  const pin2 = root.querySelector('[data-deploy-enroll-pin2]') as HTMLInputElement;
  pin1.value = '9042'; pin1.dispatchEvent(new Event('input'));
  pin2.value = '9042'; pin2.dispatchEvent(new Event('input'));
  (root.querySelector('[data-deploy-enroll-submit]') as HTMLButtonElement).click();

  expect(h.onDeployEnroll).toHaveBeenCalledTimes(1);
  expect(h.onDeployEnroll).toHaveBeenCalledWith('9042');
  expect(pin1.value).toBe('');
  expect(pin2.value).toBe('');
});

// Property: nothing can be submitted a second time while an attempt is busy,
// and the button says K3. Mutation: drop `busy` from `submit.disabled`'s
// formula; the second assertion fails.
test('a busy ceremony disables the PIN fields and the submit control, and says K3', () => {
  const root = document.createElement('div');
  renderWith(root);
  open(root);
  const pin1 = root.querySelector('[data-deploy-enroll-pin]') as HTMLInputElement;
  const pin2 = root.querySelector('[data-deploy-enroll-pin2]') as HTMLInputElement;
  pin1.value = '1111'; pin1.dispatchEvent(new Event('input'));
  pin2.value = '1111'; pin2.dispatchEvent(new Event('input'));

  renderWith(root, { busy: true, progress: 0.3 });
  expect((root.querySelector('[data-deploy-enroll-pin]') as HTMLInputElement).disabled).toBe(true);
  expect((root.querySelector('[data-deploy-enroll-submit]') as HTMLButtonElement).disabled).toBe(true);
  const toggle = root.querySelector('[data-deploy-enroll-toggle]') as HTMLButtonElement;
  expect(toggle.disabled).toBe(true);
  expect(toggle.textContent).toBe('Creating the key…');
  expect((root.querySelector('[data-deploy-enroll-panel]') as HTMLElement).hidden).toBe(true);
});

// K10: sending a stored key again is not creating one. Mutation: drop the
// `resending` branch of the label; the button reads K3 and this fails.
test('re-sending a stored key reads Sending the key…', () => {
  const root = document.createElement('div');
  renderWith(root, { hasKey: true, stage: 'unsent', busy: true, resending: true });
  expect(root.querySelector('[data-deploy-enroll-toggle]')!.textContent).toBe('Sending the key…');
  renderWith(root, { hasKey: true, stage: 'unsent', busy: true, resending: false });
  expect(root.querySelector('[data-deploy-enroll-toggle]')!.textContent).toBe('Creating the key…');
});

// Property: a local error is shown, legibly, and does not by itself hide the
// PIN fields — the operator can try again without reopening the panel.
// Mutation: leave `errorLine.hidden` at its built default (`true`) — the
// message would never appear and the first assertion fails.
test('a local failure shows its message', () => {
  const root = document.createElement('div');
  renderWith(root, { error: KEY_NOT_CREATED });
  const errorLine = root.querySelector('[data-deploy-enroll-error]') as HTMLElement;
  expect(errorLine.hidden).toBe(false);
  // K9, exactly.
  expect(errorLine.textContent).toBe('The key could not be created. Try again.');
});

// Property: the fingerprint is shown legibly once the ceremony is no longer
// busy, and not while it still is — showing a fingerprint next to "waiting
// for the server" would read as already confirmed when it is not.
// Mutation: drop `!ctx.busy` from `showFp`'s formula — the fingerprint would
// render even while busy and the first assertion fails.
test('a fingerprint is shown once the ceremony has settled, not while still busy', () => {
  const root = document.createElement('div');
  renderWith(root, { busy: true, fingerprint: 'ab12cd34' });
  expect((root.querySelector('[data-deploy-enroll-fingerprint]') as HTMLElement).hidden).toBe(true);

  renderWith(root, { busy: false, fingerprint: 'ab12cd34' });
  const fpBlock = root.querySelector('[data-deploy-enroll-fingerprint]') as HTMLElement;
  expect(fpBlock.hidden).toBe(false);
  expect(root.querySelector('[data-deploy-enroll-fp-value]')!.textContent).toBe('ab12cd34');
});

// K4: the line, the fingerprint in a code box, and Done, which tells the app
// the operator has finished at the computer. Mutation: build the value as a
// plain div rather than through `codeBox`; the class assertion fails.
test('K4 shows the fingerprint in a code box with Done, open without a tap', () => {
  const root = document.createElement('div');
  renderWith(root, { hasKey: true, stage: 'unconfirmed', fingerprint: 'ab12cd34' });
  const fpBlock = root.querySelector('[data-deploy-enroll-fingerprint]') as HTMLElement;
  expect(fpBlock.hidden).toBe(false);
  expect(fpBlock.querySelector('p')!.textContent).toBe('Type this on the computer:');
  const value = root.querySelector('[data-deploy-enroll-fp-value]') as HTMLElement;
  expect(value.classList.contains('codebox')).toBe(true);
  const done = root.querySelector('[data-deploy-enroll-done]') as HTMLButtonElement;
  expect(done.textContent).toBe('Done');
  done.click();
  expect(h.onDeployKeyDone).toHaveBeenCalledTimes(1);
});

// K5: a key the server never echoed, after a reload. Its button sends the
// same key again, and opens no PIN form. Mutation: wire Send again to
// `onDeployEnroll`; `onDeployResend` is never called.
test('K5 offers to send the stored key again', () => {
  const root = document.createElement('div');
  renderWith(root, { hasKey: true, stage: 'unsent' });
  const unsent = root.querySelector('[data-deploy-enroll-unsent]') as HTMLElement;
  expect(unsent.hidden).toBe(false);
  expect(unsent.querySelector('p')!.textContent).toBe('The key is not on the server yet.');
  expect((root.querySelector('[data-deploy-enroll-form]') as HTMLElement).hidden).toBe(true);
  const resend = root.querySelector('[data-deploy-enroll-resend]') as HTMLButtonElement;
  expect(resend.textContent).toBe('Send again');
  resend.click();
  expect(h.onDeployResend).toHaveBeenCalledTimes(1);
  expect(h.onDeployEnroll).not.toHaveBeenCalled();
});

// The button from K4 or K5 (it reads Set up deploy key there) reaches the PIN form, and Cancel goes back.
test('the button opens the PIN form over a step left waiting, and Cancel returns to it', () => {
  const root = document.createElement('div');
  renderWith(root, { hasKey: true, stage: 'unsent' });
  open(root);
  expect((root.querySelector('[data-deploy-enroll-form]') as HTMLElement).hidden).toBe(false);
  expect((root.querySelector('[data-deploy-enroll-unsent]') as HTMLElement).hidden).toBe(true);
  (root.querySelector('[data-deploy-enroll-cancel]') as HTMLButtonElement).click();
  expect((root.querySelector('[data-deploy-enroll-unsent]') as HTMLElement).hidden).toBe(false);
});

// K6 opens the form under its sentence. Cancel closes it.
test('K6 opens the PIN form with its sentence, and Cancel closes it', () => {
  const root = document.createElement('div');
  renderWith(root, { error: 'The server recorded a different key. Set up the key again.' });
  expect((root.querySelector('[data-deploy-enroll-form]') as HTMLElement).hidden).toBe(false);
  expect(root.querySelector('[data-deploy-enroll-error]')!.textContent)
    .toBe('The server recorded a different key. Set up the key again.');
  (root.querySelector('[data-deploy-enroll-cancel]') as HTMLButtonElement).click();
  expect((root.querySelector('[data-deploy-enroll-panel]') as HTMLElement).hidden).toBe(true);
});

// K7's small line, its command in a code box, shown only for a device whose
// key is not set up and with nothing open. Mutation: drop `stage === 'set' ||`
// from the hint's rule; the last assertion fails.
test('K7 says how to finish at the computer, with the command in a code box', () => {
  const root = document.createElement('div');
  renderWith(root, { hasKey: false });
  const hint = root.querySelector('[data-deploy-enroll-hint]') as HTMLElement;
  expect(hint.hidden).toBe(false);
  expect(hint.firstElementChild!.textContent).toBe('To finish, run this on the computer:');
  expect(hint.textContent).toBe('To finish, run this on the computer:sudo tunneld add-device --key-only');
  expect(hint.querySelector('.codebox')!.textContent).toBe('sudo tunneld add-device --key-only');
  renderWith(root, { hasKey: true });
  expect(hint.hidden).toBe(true);
});

// The PIN never stays in the DOM: not in a field, not in any text, once it
// has been handed off. Mutation: drop `resetFields()` from `setFormOpen`;
// the field still holds the PIN.
test('a submitted PIN is nowhere in the DOM afterwards', () => {
  const root = document.createElement('div');
  renderWith(root);
  open(root);
  const pin1 = root.querySelector('[data-deploy-enroll-pin]') as HTMLInputElement;
  const pin2 = root.querySelector('[data-deploy-enroll-pin2]') as HTMLInputElement;
  pin1.value = '738291'; pin1.dispatchEvent(new Event('input'));
  pin2.value = '738291'; pin2.dispatchEvent(new Event('input'));
  (root.querySelector('[data-deploy-enroll-submit]') as HTMLButtonElement).click();
  renderWith(root, { busy: true, progress: 0 });
  renderWith(root, { hasKey: true, stage: 'unconfirmed', fingerprint: 'ab12cd34' });
  for (const input of Array.from(root.querySelectorAll('input'))) expect(input.value).not.toContain('738291');
  expect(root.innerHTML).not.toContain('738291');
});

// Property: Cancel closes the panel and clears whatever was typed — a
// half-entered PIN must not resurface pre-filled the next time the panel is
// opened. Mutation: drop the `resetFields()` call from the cancel listener —
// the second assertion (an empty field on reopen) fails.
test('Cancel closes the panel and clears the fields', () => {
  const root = document.createElement('div');
  renderWith(root);
  open(root);
  const pin1 = root.querySelector('[data-deploy-enroll-pin]') as HTMLInputElement;
  pin1.value = '55'; pin1.dispatchEvent(new Event('input'));
  (root.querySelector('[data-deploy-enroll-cancel]') as HTMLButtonElement).click();

  expect((root.querySelector('[data-deploy-enroll-panel]') as HTMLElement).hidden).toBe(true);
  open(root);
  expect((root.querySelector('[data-deploy-enroll-pin]') as HTMLInputElement).value).toBe('');
});

// Property: this is a singleton control — there is no "different ceremony"
// case the way a deploy card has a different `request_id` — so once built,
// `previous` is always handed back unchanged in identity, only patched.
// Mirrors `deploy.test.ts`'s identical test for `renderDeployCard`.
test('renderDeployEnrollControl returns the previous node unchanged', () => {
  const first = renderDeployEnrollControl(h, ctx(), null);
  const second = renderDeployEnrollControl(h, ctx({ hasKey: true }), first);
  expect(second).toBe(first);
});

// Property: a redraw that names nothing about the ceremony differently — an
// unrelated activity-map tick, which happens every few seconds in the real
// app — must not blow away a half-typed PIN or its focus. Mutation: as the
// brief names it for the deploy card — always build fresh in
// `renderDeployEnrollControl` instead of returning `previous`. Demonstrated
// below by actually reverting the reuse (`const wrap = buildEnrollControl(h);`
// unconditionally) and watching the second and third assertions fail, then
// reverted before committing.
test('a redraw with nothing about the ceremony changed leaves a half-typed PIN and its focus alone', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  renderWith(root);
  open(root);

  const pin1 = root.querySelector('[data-deploy-enroll-pin]') as HTMLInputElement;
  pin1.value = '77';
  pin1.dispatchEvent(new Event('input'));
  pin1.focus();
  expect(document.activeElement).toBe(pin1);

  // An unrelated redraw — the activity map ticking over with nothing about
  // the enrolment ceremony changed.
  renderWith(root, {}, NOW + 5_000);

  const after = root.querySelector('[data-deploy-enroll-pin]') as HTMLInputElement;
  expect(after).toBe(pin1);                    // the same node, not a replacement
  expect(after.value).toBe('77');
  expect(document.activeElement).toBe(after);   // on iOS, losing this dismisses the keyboard
  // The panel is still open too — a redraw must not silently close it either.
  expect((root.querySelector('[data-deploy-enroll-panel]') as HTMLElement).hidden).toBe(false);

  root.remove();
});

// Property: the masthead sits directly under the deploy card when one is
// showing, and under the header when none is — "next to the build id"
// (operator's own placement decision) holds regardless of what else the
// screen is drawing above it.
test('the control sits on the settings screen, under a status line that is not it', () => {
  // The old masthead had one button doing two jobs: its label was sometimes an
  // instruction and sometimes a status, which is why it read as unclear what it
  // was for. The line above it says whether this phone has a key; the button
  // says what tapping it does.
  const root = document.createElement('div');
  renderWith(root);
  const status = root.querySelector('[data-deploy-key-status]') as HTMLElement;
  const control = root.querySelector('[data-deploy-enroll]') as HTMLElement;
  expect(status).toBeTruthy();
  expect(control).toBeTruthy();
  expect(status.compareDocumentPosition(control) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  expect(root.querySelector('[data-build-id]')!.textContent).toBe('Build0.1.0+build-abc123');
});

test('the status line names the state, and the button names the action', () => {
  const root = document.createElement('div');
  renderWith(root, { hasKey: false });
  expect(root.querySelector('[data-deploy-key-status]')!.textContent).toBe('No deploy key on this device.');
  renderWith(root, { hasKey: true });
  expect(root.querySelector('[data-deploy-key-status]')!.textContent).toBe('Deploy key set up on this device.');
});

// K8 only once Done was tapped (stage `set`), K7's line only with no key, and
// no line at all during K4 (`unconfirmed`) or K5 (`unsent`), where neither
// would be true. Mutation: draw the K7 line for every stage but `set`; the
// K4 and K5 rows fail.
test('each key stage has its own status line and button word', () => {
  const root = document.createElement('div');
  const status = () => root.querySelector('[data-deploy-key-status]')!.textContent;
  const button = () => root.querySelector('[data-deploy-enroll-toggle]')!.textContent;
  const rows: Array<[Partial<DeployEnrollView>, string, string]> = [
    [{ hasKey: false, stage: 'none' }, 'No deploy key on this device.', 'Set up deploy key'],
    [{ hasKey: true, stage: 'unsent' }, '', 'Set up deploy key'],
    [{ hasKey: true, stage: 'unconfirmed', fingerprint: 'ab12cd34' }, '', 'Set up deploy key'],
    [{ hasKey: true, stage: 'set' }, 'Deploy key set up on this device.', 'Replace key'],
  ];
  for (const [over, line, word] of rows) {
    renderWith(root, over);
    const hidden = (root.querySelector('[data-deploy-key-status]') as HTMLElement).hidden;
    expect([over.stage, status(), hidden, button()]).toEqual([over.stage, line, line === '', word]);
  }
});

// @vitest-environment jsdom
// Deploy approval depends on a PIN-wrapped key created by this control.
// Check mismatched PINs, progress and errors, and DOM reuse that preserves
// a partially typed PIN and focus during redraws.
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

// Exercise PIN and focus preservation through the settings screen that
// contains the enrolment control.
function renderWith(root: HTMLElement, over: Partial<DeployEnrollView> = {}, _now = NOW): void {
  renderSettings(root, { buildId: '0.1.0+build-abc123', server: '10.7.0.1:8443', deployEnroll: ctx(over), display: { formatMessages: true, thinkingAnimation: true } }, h);
}

function open(root: HTMLElement): void {
  (root.querySelector('[data-deploy-enroll-toggle]') as HTMLButtonElement).click();
}

// Mutation: choose the label from `ctx.busy` instead of whether
// `keyStageOf(ctx)` is `set`.
// The Replace key assertion fails because the idle control shows Set up deploy key.
test('the button reads Set up deploy key without a key and Replace key with one', () => {
  const root = document.createElement('div');
  renderWith(root, { hasKey: false });
  expect(root.querySelector('[data-deploy-enroll-toggle]')!.textContent).toBe('Set up deploy key');
  renderWith(root, { hasKey: true });
  expect(root.querySelector('[data-deploy-enroll-toggle]')!.textContent).toBe('Replace key');
});

// The replacement warning is excluded from the approved wording.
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

// Apply the deploy card's digits-only PIN rule on input.
// Mutation: omit the non-digit replacement in the input listener.
// The PIN retains letters, failing the value assertion.
test('the PIN fields strip anything that is not a digit as it is typed', () => {
  const root = document.createElement('div');
  renderWith(root);
  open(root);
  const pin1 = root.querySelector('[data-deploy-enroll-pin]') as HTMLInputElement;
  pin1.value = '12ab34';
  pin1.dispatchEvent(new Event('input'));
  expect(pin1.value).toBe('1234');
});

// Choosing a new PIN requires `MIN_PIN_LENGTH`, unlike entering an existing
// PIN on a deploy card. Allowing a single digit would leave the stored key
// vulnerable to trivial offline guessing. See the rationale at `MIN_PIN_LENGTH`
// in `deploy-enroll.ts`.
// Mutation: reduce `refreshSubmit` to checking nonempty input as the deploy
// card does. The two-digit fixture enables Submit, failing the disabled assertion.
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

// A mismatched confirmation must stop generation, wrapping and sending:
// the operator may not be able to unwrap a key under the unintended PIN.
// Mutation: omit `pin1.value !== pin2.value` in the submit handler.
// The handler calls `onDeployEnroll` with the first PIN and leaves the mismatch
// notice hidden, failing both the no-call assertion and the visible-notice assertion.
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

// Clear the submitted PIN immediately rather than retaining it in the DOM.
// Mutation: omit the post-submit clear. Swapping the two matching values
// cannot test this property because those values are equal.
// Retaining the PIN fails the empty-value assertions for both fields.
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

// Prevent duplicate enrolment while busy.
// Mutation: omit `busy` from the submit-disable condition.
// Submit stays enabled, failing the submit-disabled assertion.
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

// Resending uses the stored key without generating another.
// Mutation: omit the `resending` label branch.
// The first label assertion fails because resending displays Creating the key…
test('re-sending a stored key reads Sending the key…', () => {
  const root = document.createElement('div');
  renderWith(root, { hasKey: true, stage: 'unsent', busy: true, resending: true });
  expect(root.querySelector('[data-deploy-enroll-toggle]')!.textContent).toBe('Sending the key…');
  renderWith(root, { hasKey: true, stage: 'unsent', busy: true, resending: false });
  expect(root.querySelector('[data-deploy-enroll-toggle]')!.textContent).toBe('Creating the key…');
});

// A local failure must allow retry without reopening the PIN panel.
// Mutation: leave `errorLine.hidden` at its initial value of `true`.
// The visible-error assertion fails.
test('a local failure shows its message', () => {
  const root = document.createElement('div');
  renderWith(root, { error: KEY_NOT_CREATED });
  const errorLine = root.querySelector('[data-deploy-enroll-error]') as HTMLElement;
  expect(errorLine.hidden).toBe(false);
  expect(errorLine.textContent).toBe('The key could not be created. Try again.');
});

// Showing the fingerprint while busy would imply server confirmation
// before it arrives. Mutation: omit the busy early return in `panelMode`.
// The fingerprint appears while busy, failing the first hidden assertion.
test('a fingerprint is shown once the ceremony has settled, not while still busy', () => {
  const root = document.createElement('div');
  renderWith(root, { busy: true, fingerprint: 'ab12cd34' });
  expect((root.querySelector('[data-deploy-enroll-fingerprint]') as HTMLElement).hidden).toBe(true);

  renderWith(root, { busy: false, fingerprint: 'ab12cd34' });
  const fpBlock = root.querySelector('[data-deploy-enroll-fingerprint]') as HTMLElement;
  expect(fpBlock.hidden).toBe(false);
  expect(root.querySelector('[data-deploy-enroll-fp-value]')!.textContent).toBe('ab12cd34');
});

// Done records that the operator finished the computer-side step.
// Mutation: render the fingerprint as a plain div instead of a code box.
// The `codebox` class assertion fails.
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

// After reload, an unacknowledged stored key must be resent rather than
// recreated. Mutation: send the action to `onDeployEnroll` instead of
// `onDeployResend`.
// The resend-call assertion fails because no resend is requested.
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

test('the button opens the PIN form over a step left waiting, and Cancel returns to it', () => {
  const root = document.createElement('div');
  renderWith(root, { hasKey: true, stage: 'unsent' });
  open(root);
  expect((root.querySelector('[data-deploy-enroll-form]') as HTMLElement).hidden).toBe(false);
  expect((root.querySelector('[data-deploy-enroll-unsent]') as HTMLElement).hidden).toBe(true);
  (root.querySelector('[data-deploy-enroll-cancel]') as HTMLButtonElement).click();
  expect((root.querySelector('[data-deploy-enroll-unsent]') as HTMLElement).hidden).toBe(false);
});

test('K6 opens the PIN form with its sentence, and Cancel closes it', () => {
  const root = document.createElement('div');
  renderWith(root, { error: 'The server recorded a different key. Set up the key again.' });
  expect((root.querySelector('[data-deploy-enroll-form]') as HTMLElement).hidden).toBe(false);
  expect(root.querySelector('[data-deploy-enroll-error]')!.textContent)
    .toBe('The server recorded a different key. Set up the key again.');
  (root.querySelector('[data-deploy-enroll-cancel]') as HTMLButtonElement).click();
  expect((root.querySelector('[data-deploy-enroll-panel]') as HTMLElement).hidden).toBe(true);
});

// The computer-side setup hint applies only without a key and with no
// panel open. Mutation: omit the `stage === 'set' ||` guard.
// The hint remains visible with a set-up key, failing the final hidden assertion.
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

// The handed-off PIN must be absent from both fields and other DOM text.
// Mutation: omit `resetFields()` from `setFormOpen`.
// The fields retain the submitted PIN, failing the input-value assertions.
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

// Cancel must prevent a partially entered PIN from reappearing on reopen.
// Mutation: omit `resetFields()` from `setFormOpen`, which Cancel calls.
// The reopened field retains the partial PIN, failing the empty-value assertion.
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

// Enrolment is a singleton control. Unlike deploy cards, it has no
// request identity that requires replacement of the previous node.
test('renderDeployEnrollControl returns the previous node unchanged', () => {
  const first = renderDeployEnrollControl(h, ctx(), null);
  const second = renderDeployEnrollControl(h, ctx({ hasKey: true }), first);
  expect(second).toBe(first);
});

// An unrelated redraw must preserve the PIN and focus. Rebuilding
// `buildEnrollControl(h)` unconditionally was observed to fail the
// identity and focus assertions.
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

  // Simulate an activity update without changing enrolment state.
  renderWith(root, {}, NOW + 5_000);

  const after = root.querySelector('[data-deploy-enroll-pin]') as HTMLInputElement;
  expect(after).toBe(pin1);
  expect(after.value).toBe('77');
  expect(document.activeElement).toBe(after);   // Losing focus dismisses the iOS keyboard.
  // Preserve the open panel through the redraw too.
  expect((root.querySelector('[data-deploy-enroll-panel]') as HTMLElement).hidden).toBe(false);

  root.remove();
});

// Settings places enrolment under its key-status line beside the build id.
test('the control sits on the settings screen, under a status line that is not it', () => {
  // Keep key state in the status line and the button's action in its label
  // so the button's purpose remains clear.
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

// Only `set`, after Done, confirms setup. The `unsent` and `unconfirmed`
// stages must not claim either no key or completed setup.
// Mutation: show the no-key line for every stage except `set`.
// The status assertions for `unconfirmed` and `unsent` fail.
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

/**
 * The device wraps its generated deploy key under the PIN, stores the key as
 * unsent, and sends its public half. It checks the server's echoed fingerprint
 * against its own and displays only the locally computed value. The operator
 * types that value at `sudo tunneld add-device --key-only`, then taps Done.
 * The desk command trusts the candidate matching the typed fingerprint. It
 * cannot establish that the operator copied the device's local fingerprint.
 * Reloads preserve the setup step: offer Send again until the echo arrives,
 * then show the fingerprint again.
 *
 * Reuse the PIN inputs across redraws to preserve typed digits and the iOS
 * keyboard. Compare two PIN entries before generating a key: a key wrapped
 * under a forgotten PIN can only be replaced.
 */
import { codeBox, el } from './parts.js';
import type { Handlers } from './types.js';

/** Exclude trivial single-digit PINs. This product limit is not a cryptographic
 *  strength guarantee: `DEPLOY_ARGON2_OPTS` supplies the protection against
 *  offline guessing of a stolen wrapped key, and short PINs remain weak.
 *  Four digits match existing fixtures and a familiar twice-typed PIN length. */
const MIN_PIN_LENGTH = 4;

/** Project the deploy model into Settings without making the model import views. */
export interface DeployEnrollView {
  /** A wrapped key may be present before setup finishes. Use `stage` for labels. */
  hasKey: boolean;
  /** Covers key creation and sending until the server echoes the key. */
  busy: boolean;
  /** Distinguish resending a stored key from creating a new one while busy. */
  resending?: boolean;
  /** Wrapping completion fraction, or `null`. Do not render it: the vendored
   *  Argon2id does not yield for painting, so only its final value would appear. */
  progress: number | null;
  /** A key-creation failure or mismatched server echo, displayed in the form. */
  error: string | null;
  /** Display only the locally computed fingerprint after a matching server echo. */
  fingerprint: string | null;
  /** Omission represents older storage: `set` with a key, `none` without one. */
  stage?: 'none' | 'unsent' | 'unconfirmed' | 'set';
}

export function keyStageOf(ctx: DeployEnrollView): 'none' | 'unsent' | 'unconfirmed' | 'set' {
  return ctx.stage ?? (ctx.hasKey ? 'set' : 'none');
}

/** The `fp` mode displays the fingerprint for desk entry. The `unsent` mode
 *  offers to resend a key the server has not echoed. */
type PanelMode = 'closed' | 'form' | 'fp' | 'unsent';

function panelMode(wrap: HTMLElement, ctx: DeployEnrollView): PanelMode {
  if (ctx.busy) return 'closed';
  // An explicit Replace key tap must open the form even during unfinished setup.
  const asked = wrap.getAttribute('data-form-open');
  if (asked === 'open') return 'form';
  if (ctx.fingerprint !== null) return 'fp';
  if (ctx.stage === 'unsent') return 'unsent';
  // Show the form for an error unless the operator explicitly closed it.
  if (ctx.error !== null && asked !== 'shut') return 'form';
  return 'closed';
}

function refreshSubmit(wrap: HTMLElement): void {
  const pin1 = wrap.querySelector('[data-deploy-enroll-pin]') as HTMLInputElement;
  const pin2 = wrap.querySelector('[data-deploy-enroll-pin2]') as HTMLInputElement;
  const submit = wrap.querySelector('[data-deploy-enroll-submit]') as HTMLButtonElement;
  const busy = wrap.getAttribute('data-enroll-busy') === 'true';
  submit.disabled = busy || pin1.value.length < MIN_PIN_LENGTH || pin2.value.length < MIN_PIN_LENGTH;
}

/** Patch the existing control so redraws preserve PIN input state. */
function applyEnrollContext(wrap: HTMLElement, ctx: DeployEnrollView): void {
  wrap.setAttribute('data-has-key', String(ctx.hasKey));
  wrap.setAttribute('data-enroll-busy', String(ctx.busy));
  // Listeners need the latest context even without a new server answer.
  (wrap as HTMLElement & { _ctx?: DeployEnrollView })._ctx = ctx;

  const q = (sel: string) => wrap.querySelector(sel) as HTMLElement;
  const toggle = q('[data-deploy-enroll-toggle]') as HTMLButtonElement;
  const panel = q('[data-deploy-enroll-panel]');
  const form = q('[data-deploy-enroll-form]');
  const pin1 = q('[data-deploy-enroll-pin]') as HTMLInputElement;
  const pin2 = q('[data-deploy-enroll-pin2]') as HTMLInputElement;
  const cancel = q('[data-deploy-enroll-cancel]') as HTMLButtonElement;
  const errorLine = q('[data-deploy-enroll-error]');
  const fpBlock = q('[data-deploy-enroll-fingerprint]');
  const fpSlot = q('[data-deploy-enroll-fp-slot]');
  const unsent = q('[data-deploy-enroll-unsent]');
  const hint = q('[data-deploy-enroll-hint]');

  // Setup ends at Done, after sending the key and displaying its fingerprint.
  const stage = keyStageOf(ctx);
  toggle.textContent = ctx.busy
    ? (ctx.resending === true ? 'Sending the key…' : 'Creating the key…')
    : stage === 'set' ? 'Replace key' : 'Set up deploy key';
  toggle.disabled = ctx.busy;

  const mode = panelMode(wrap, ctx);
  wrap.setAttribute('data-panel-mode', mode);
  panel.hidden = mode === 'closed';
  form.hidden = mode !== 'form';
  fpBlock.hidden = mode !== 'fp';
  unsent.hidden = mode !== 'unsent';
  toggle.setAttribute('aria-pressed', String(mode === 'form'));

  pin1.disabled = ctx.busy;
  pin2.disabled = ctx.busy;
  cancel.disabled = ctx.busy;
  refreshSubmit(wrap);

  errorLine.hidden = ctx.error === null;
  errorLine.textContent = ctx.error ?? '';

  // Preserve text selection across redraws when the fingerprint is unchanged.
  const shown = mode === 'fp' ? ctx.fingerprint! : '';
  if (fpSlot.getAttribute('data-fp') !== shown) {
    fpSlot.setAttribute('data-fp', shown);
    const box = codeBox(shown);
    box.setAttribute('data-deploy-enroll-fp-value', '');
    fpSlot.replaceChildren(...(shown ? [box] : []));
  }

  // Show the desk instruction before setup, outside the expanded panels.
  hint.hidden = stage === 'set' || ctx.busy || mode !== 'closed';
}

/** Build once so later context updates retain inputs and listeners. */
function buildEnrollControl(h: Handlers): HTMLElement {
  const wrap = el('div', { className: 'deployenroll' });
  wrap.setAttribute('data-deploy-enroll', '');
  wrap.setAttribute('data-form-open', 'auto');
  const current = (): DeployEnrollView | undefined =>
    (wrap as HTMLElement & { _ctx?: DeployEnrollView })._ctx;
  const redraw = (): void => { const c = current(); if (c) applyEnrollContext(wrap, c); };

  const toggle = el('button', { className: 'btn btn--sm' }, 'Set up deploy key') as HTMLButtonElement;
  toggle.setAttribute('data-deploy-enroll-toggle', '');
  toggle.setAttribute('aria-pressed', 'false');

  const panel = el('div', { className: 'deployenroll-panel' });
  panel.setAttribute('data-deploy-enroll-panel', '');
  panel.hidden = true;

  const form = el('div', { className: 'deployenroll-form' });
  form.setAttribute('data-deploy-enroll-form', '');
  form.hidden = true;
  const intro = el('p', { className: 'deployenroll-intro' },
    'Choose a PIN of at least 4 digits. Forgetting the PIN requires setting up a new key.');

  const pinInput = (attr: string, words: string): [HTMLElement, HTMLInputElement] => {
    const field = el('div', { className: 'field deployenroll-pin-field' });
    const input = el('input') as HTMLInputElement;
    input.type = 'text';
    input.autocomplete = 'off';
    input.setAttribute('inputmode', 'numeric');
    input.setAttribute('pattern', '[0-9]*');
    input.placeholder = words;
    input.setAttribute('aria-label', words);
    input.setAttribute(attr, '');
    field.appendChild(input);
    return [field, input];
  };
  const [pinField1, pin1] = pinInput('data-deploy-enroll-pin', 'Choose a PIN');
  const [pinField2, pin2] = pinInput('data-deploy-enroll-pin2', 'Enter it again');

  const mismatch = el('div', { className: 'deployenroll-mismatch' }, 'The two PINs differ.');
  mismatch.setAttribute('data-deploy-enroll-mismatch', '');
  mismatch.setAttribute('role', 'status');
  mismatch.hidden = true;

  const buttonRow = el('div', { className: 'deployenroll-buttons' });
  const submit = el('button', { className: 'btn btn--sm btn--accent' }, 'Create key') as HTMLButtonElement;
  submit.setAttribute('data-deploy-enroll-submit', '');
  submit.disabled = true;
  const cancel = el('button', { className: 'btn btn--sm' }, 'Cancel') as HTMLButtonElement;
  cancel.setAttribute('data-deploy-enroll-cancel', '');
  buttonRow.append(cancel, submit);

  const errorLine = el('div', { className: 'deployenroll-error' });
  errorLine.setAttribute('data-deploy-enroll-error', '');
  errorLine.setAttribute('role', 'status');
  errorLine.hidden = true;
  form.append(intro, pinField1, pinField2, mismatch, buttonRow, errorLine);

  const fpBlock = el('div', { className: 'deployenroll-fingerprint' });
  fpBlock.setAttribute('data-deploy-enroll-fingerprint', '');
  fpBlock.setAttribute('role', 'status');
  fpBlock.hidden = true;
  fpBlock.appendChild(el('p', {}, 'Type this on the computer:'));
  const fpSlot = el('div', {});
  fpSlot.setAttribute('data-deploy-enroll-fp-slot', '');
  fpBlock.appendChild(fpSlot);
  const done = el('button', { className: 'btn btn--sm' }, 'Done') as HTMLButtonElement;
  done.setAttribute('data-deploy-enroll-done', '');
  fpBlock.appendChild(done);

  const unsent = el('div', { className: 'deployenroll-unsent' });
  unsent.setAttribute('data-deploy-enroll-unsent', '');
  unsent.hidden = true;
  unsent.appendChild(el('p', { className: 'deployenroll-intro' }, 'The key is not on the server yet.'));
  const resend = el('button', { className: 'btn btn--sm btn--accent' }, 'Send again') as HTMLButtonElement;
  resend.setAttribute('data-deploy-enroll-resend', '');
  unsent.appendChild(resend);

  panel.append(form, fpBlock, unsent);

  const hint = el('div', { className: 'deployenroll-hint' });
  hint.setAttribute('data-deploy-enroll-hint', '');
  hint.append(
    el('span', {}, 'To finish, run this on the computer:'),
    codeBox('sudo tunneld add-device --key-only'),
  );

  wrap.append(toggle, panel, hint);

  // Clear both PIN fields on every exit so hidden inputs retain no PIN.
  const resetFields = (): void => {
    pin1.value = '';
    pin2.value = '';
    mismatch.hidden = true;
    refreshSubmit(wrap);
  };
  const setFormOpen = (open: 'open' | 'shut' | 'auto'): void => {
    wrap.setAttribute('data-form-open', open);
    if (open !== 'open') resetFields();
    redraw();
  };
  toggle.addEventListener('click', () => {
    if (toggle.disabled) return;
    setFormOpen(wrap.getAttribute('data-panel-mode') === 'form' ? 'shut' : 'open');
  });
  cancel.addEventListener('click', () => setFormOpen('shut'));
  done.addEventListener('click', () => h.onDeployKeyDone?.());
  resend.addEventListener('click', () => h.onDeployResend?.());
  for (const inp of [pin1, pin2]) {
    inp.addEventListener('input', () => {
      const digits = inp.value.replace(/[^0-9]/g, '');
      if (digits !== inp.value) inp.value = digits;
      mismatch.hidden = true;
      refreshSubmit(wrap);
    });
  }
  submit.addEventListener('click', () => {
    if (submit.disabled) return;
    if (pin1.value !== pin2.value) {
      mismatch.hidden = false;
      return;
    }
    const pin = pin1.value;
    // Clear the inputs before handing the captured PIN to the handler.
    setFormOpen('auto');
    h.onDeployEnroll?.(pin);
  });

  return wrap;
}

/** The enrolment renderer preserves the supplied node's identity and patches its contents. */
export function renderDeployEnrollControl(h: Handlers, ctx: DeployEnrollView, previous: HTMLElement | null): HTMLElement {
  const wrap = previous ?? buildEnrollControl(h);
  applyEnrollContext(wrap, ctx);
  return wrap;
}

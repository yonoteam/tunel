/**
 * The deploy-key control in Settings: set up a key with a PIN, show its
 * fingerprint for the operator to type at the computer, and tap Done.
 *
 * The device generates the key, wraps it under the PIN, stores it with its
 * public half marked not yet sent, and sends the public half. The server
 * echoes a fingerprint; the device compares it with its own and shows only
 * its own (`fingerprint` in the view). The operator types that at the
 * computer (`sudo tunneld add-device --key-only`, which trusts exactly what
 * was typed), then taps Done. A reload at any point lands on the same step:
 * a key never echoed offers "Send again", and an echoed one shows its
 * fingerprint again.
 *
 * **Built once and patched thereafter.** The PIN fields are real inputs a
 * redraw must not blow away mid-entry, on iOS at the cost of the keyboard as
 * well as the digits. **The PIN is asked for twice**, and compared here before
 * anything is generated: a key wrapped under a PIN nobody can recall can only
 * be replaced.
 */
import { codeBox, el } from './parts.js';
import type { Handlers } from './types.js';

/** The shortest PIN this control will let the operator choose. Not asked to
 *  be strong on its own — `deploy-identity.ts`'s own comment on
 *  `DEPLOY_ARGON2_OPTS` says the Argon2id cost is the *entire* margin
 *  against an offline guess of a stolen wrapped blob, and a PIN this short
 *  is still weak by that measure — only asked to rule out the worst case: a
 *  single digit chosen for speed, wrapping a key that then cannot be
 *  meaningfully protected at all. Four matches every PIN this codebase's own
 *  fixtures use elsewhere (the approve card's tests, `views/deploy.ts`'s own
 *  scenarios) and is a familiar length to type twice without it feeling like
 *  a password. This is a product decision made here, not derived from
 *  anything cryptographic — there is no formula that makes 4 the right
 *  number rather than 6. */
const MIN_PIN_LENGTH = 4;

/** What Settings needs to know about the deploy key, projected from
 *  `model/deploy.ts`'s own fields. The model tree imports no view module, so
 *  this is the one place the two are checked against each other. */
export interface DeployEnrollView {
  /** Whether this device holds a wrapped deploy key, in any stage. The status
   *  line and the button's word follow `stage`, not this. */
  hasKey: boolean;
  /** A key is being created, or sent and waiting for the server's echo. */
  busy: boolean;
  /** While busy: a stored key is being sent again (K10) rather than a new one
   *  created (K3). */
  resending?: boolean;
  /** The Argon2id completion fraction while wrapping, or `null`. Not drawn:
   *  the vendored Argon2id never yields to a paint, so a percentage would
   *  only ever be seen at its last value. */
  progress: number | null;
  /** A sentence about what went wrong, drawn in the form: the server echoed
   *  a different key, or the key could not be created. */
  error: string | null;
  /** The fingerprint to type at the computer, as this device computed it from
   *  its own key, once the server has echoed that key. Never the server's
   *  value. */
  fingerprint: string | null;
  /** How far the stored key's setup got. Absent reads as `set` for a device
   *  with a key and `none` without, which is what an older key is. */
  stage?: 'none' | 'unsent' | 'unconfirmed' | 'set';
}

/** The stage, with an absent one read as the comment on `stage` says. */
export function keyStageOf(ctx: DeployEnrollView): 'none' | 'unsent' | 'unconfirmed' | 'set' {
  return ctx.stage ?? (ctx.hasKey ? 'set' : 'none');
}

/** What the box under the button is showing. `form` is the PIN form; `fp`
 *  the fingerprint to type at the computer; `unsent` the offer to send a key
 *  the server has not echoed; `closed` nothing. */
type PanelMode = 'closed' | 'form' | 'fp' | 'unsent';

function panelMode(wrap: HTMLElement, ctx: DeployEnrollView): PanelMode {
  if (ctx.busy) return 'closed';
  // The operator's own tap on the button wins over a step left waiting, so
  // "Replace key" always reaches the form.
  const asked = wrap.getAttribute('data-form-open');
  if (asked === 'open') return 'form';
  if (ctx.fingerprint !== null) return 'fp';
  if (ctx.stage === 'unsent') return 'unsent';
  // A sentence about the last attempt opens the form it is about, until the
  // operator closes it.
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

/** Pushes the per-render facts onto the control's shell, the only thing a
 *  reused render touches. */
function applyEnrollContext(wrap: HTMLElement, ctx: DeployEnrollView): void {
  wrap.setAttribute('data-has-key', String(ctx.hasKey));
  wrap.setAttribute('data-enroll-busy', String(ctx.busy));
  // Kept so a redraw that arrives without a new answer can re-draw the same
  // box, and read back by the listeners below.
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

  // "Replace key" only once the key is set up (after Done). During the
  // fingerprint step or a key not yet sent, the key is not set up.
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

  // The code box is replaced only when the fingerprint changes, so a redraw
  // does not move a selection the operator may be holding on it.
  const shown = mode === 'fp' ? ctx.fingerprint! : '';
  if (fpSlot.getAttribute('data-fp') !== shown) {
    fpSlot.setAttribute('data-fp', shown);
    const box = codeBox(shown);
    box.setAttribute('data-deploy-enroll-fp-value', '');
    fpSlot.replaceChildren(...(shown ? [box] : []));
  }

  // The computer's half of the setup, said where a key is first set up.
  hint.hidden = stage === 'set' || ctx.busy || mode !== 'closed';
}

/** Builds the control's shell: every element `applyEnrollContext` patches,
 *  and every listener, exactly once. */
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

  // K1: the PIN form.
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

  // K4: the fingerprint, in a code box, and Done.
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

  // K5: a key the server has not echoed, offered for sending again.
  const unsent = el('div', { className: 'deployenroll-unsent' });
  unsent.setAttribute('data-deploy-enroll-unsent', '');
  unsent.hidden = true;
  unsent.appendChild(el('p', { className: 'deployenroll-intro' }, 'The key is not on the server yet.'));
  const resend = el('button', { className: 'btn btn--sm btn--accent' }, 'Send again') as HTMLButtonElement;
  resend.setAttribute('data-deploy-enroll-resend', '');
  unsent.appendChild(resend);

  panel.append(form, fpBlock, unsent);

  // K7's small line, with its command in a code box.
  const hint = el('div', { className: 'deployenroll-hint' });
  hint.setAttribute('data-deploy-enroll-hint', '');
  hint.append(
    el('span', {}, 'To finish, run this on the computer:'),
    codeBox('sudo tunneld add-device --key-only'),
  );

  wrap.append(toggle, panel, hint);

  // A typed PIN has no business in the DOM once the form that asked for it
  // is gone, so every way out of the form clears both fields.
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
    // Handed off, then cleared at once: the form closes, and nothing typed
    // into it stays behind.
    setFormOpen('auto');
    h.onDeployEnroll?.(pin);
  });

  return wrap;
}

/** The deploy-key control. `previous`, when given, is always returned
 *  unchanged (only patched): there is exactly one of these. */
export function renderDeployEnrollControl(h: Handlers, ctx: DeployEnrollView, previous: HTMLElement | null): HTMLElement {
  const wrap = previous ?? buildEnrollControl(h);
  applyEnrollContext(wrap, ctx);
  return wrap;
}

/**
 * Use a bottom sheet like the other pickers and the header's compact control.
 * It is easier to reach on a large phone than a menu under the banner and
 * reuses geometry already measured by the device tests.
 *
 * A model tap sends the request without confirmation. Show a pending arrow
 * under the banner, rather than claiming success here: the switch takes effect
 * on the next turn and is not confirmed by the tap.
 */
import { dismissible, el } from './parts.js';
import type { HarnessModelSwitch } from '../model/types.js';
import type { ModelRow } from './types.js';

/** Restarting loads the deployed shim. A deploy does not update a running
 *  resident, whose older shim may not report its model. */
export const NOTHING_REPORTED = 'Unknown. Restart the session to see it.';

/** Restarting can resolve a missing answer from an older running shim. */
const DID_NOT_ANSWER = 'The session didn’t answer. Restart it, then try again.';

/** Pending and accepted requests use the banner arrow without another message.
 *  Preserve server refusal detail: an unlisted model requires another choice,
 *  while a resident with no reported model list may require a restart. */
export function switchStatusText(s: HarnessModelSwitch): string | null {
  if (s.state === 'pending') return null;
  if (s.state === 'unacknowledged') return DID_NOT_ANSWER;
  switch (s.result) {
    case 'accepted':
      return null;
    case 'busy':
      return 'Busy mid-turn — try again in a moment.';
    case 'unanswered':
      return DID_NOT_ANSWER;
    case 'refused':
    case 'failed':
      // Preserve the control plane's refusal or harness's failure explanation.
      return s.detail ?? `Failed (${s.result}).`;
    default:
      return `Failed (${s.result ?? 'unknown'}).`;
  }
}

/** The status class treats `busy` as informational: nothing was attempted or lost, and retrying
 *  after the turn can succeed. */
export function switchStatusClass(s: HarnessModelSwitch): string {
  if (s.state === 'pending') return 'is-pending';
  if (s.state === 'unacknowledged') return 'is-halt';
  if (s.result === 'accepted') return 'is-pending';
  if (s.result === 'busy') return 'is-pending';
  return 'is-halt';
}

export interface ModelSheetView {
  readonly modelId: string;
  readonly row?: ModelRow;
  /** Supply `reportedHarnessModel`, shared with the banner, so both screens
   *  apply the fallback for shims predating the row field consistently. */
  readonly reported?: string;
  readonly status?: HarnessModelSwitch;
}

export interface ModelSheetHandlers {
  onSetHarnessModel(modelId: string, harnessModel: string): void;
  onCloseModelPicker(): void;
}

export function renderModelSheet(v: ModelSheetView, h: ModelSheetHandlers): HTMLElement {
  const { reported, status } = v;
  const offered = v.row?.harness_models ?? [];

  const wrap = el('div', { className: 'sheetwrap' });
  wrap.setAttribute('data-model-sheet-wrap', '');
  // A click bubbling from inside the sheet must not dismiss it.
  wrap.addEventListener('click', (ev) => { if (ev.target === wrap) h.onCloseModelPicker(); });

  const sheet = el('div', { className: 'sheet' });
  sheet.setAttribute('data-model-sheet', v.modelId);
  sheet.setAttribute('role', 'dialog');
  sheet.setAttribute('aria-modal', 'true');
  sheet.appendChild(el('h3', {}, 'Model'));

  if (reported !== undefined && reported !== '') {
    // Display the reported id verbatim. Claude offers aliases but reports full
    // ids, so this line identifies its model even when no offered row matches.
    const now = el('p', { className: 'hint' });
    now.appendChild(el('span', { className: 'model-now-label' }, 'now'));
    const value = el('span', { className: 'model-now' }, reported);
    value.setAttribute('data-model-now', reported);
    now.append(' ', value);
    sheet.appendChild(now);
  } else {
    const none = el('p', { className: 'hint' }, NOTHING_REPORTED);
    none.setAttribute('data-model-none', '');
    sheet.appendChild(none);
  }

  for (const name of offered) {
    const btn = el('button', { className: 'btn btn--wide' }, name) as HTMLButtonElement;
    btn.setAttribute('data-harness-model', name);
    // Require exact equality. Prefix matching offered aliases such as `opus`
    // to reported ids such as `claude-opus-5` could mark the wrong paid model.
    if (reported !== undefined && name === reported) {
      btn.setAttribute('data-model-current', '');
      btn.setAttribute('aria-current', 'true');
      // Include a visible mark as well as machine-readable attributes.
      const tick = el('span', { className: 'model-tick' }, '✓');
      tick.setAttribute('aria-hidden', 'true');
      btn.prepend(tick, ' ');
    }
    btn.addEventListener('click', () => h.onSetHarnessModel(v.modelId, name));
    sheet.appendChild(btn);
  }

  if (status) {
    const line = switchStatusText(status);
    if (line !== null) {
      const banner = el('div', { className: `statusbanner ${switchStatusClass(status)}` });
      banner.setAttribute('data-model-status', status.state);
      if (status.result !== undefined) banner.setAttribute('data-model-result', status.result);
      banner.setAttribute('role', 'status');
      banner.appendChild(el('div', { className: 's-main' }, line));
      // Key dismissal by nonce so the next switch shows its outcome again.
      const red = switchStatusClass(status) === 'is-halt';
      const key = `model:${v.modelId}:${status.nonce ?? `${status.state}:${status.result ?? ''}`}`;
      if (!red || dismissible(banner, key)) sheet.appendChild(banner);
    }
  }

  // Keep an explicit dismiss button, styled like other sheets. A resident
  // without an offered list otherwise provides no control to exit the modal.
  const no = el('button', { className: 'btn btn--wide' }, 'Not now') as HTMLButtonElement;
  no.setAttribute('data-model-sheet-no', '');
  no.addEventListener('click', () => h.onCloseModelPicker());
  sheet.appendChild(no);

  wrap.appendChild(sheet);
  return wrap;
}

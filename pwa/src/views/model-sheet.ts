/**
 * Which model this resident's harness runs, and the way to change it.
 *
 * A bottom sheet, not a menu anchored under the banner that opens it. Every
 * other picker in this app is a sheet — the harness chooser, the compact
 * confirmation, the removal confirmation — and the compact sheet is exact
 * precedent for this one: a control in the top corner of the session bar
 * opening a sheet at the bottom of the screen. The top of a large phone is the
 * hardest place to reach, and an anchored panel would be new geometry that
 * nothing in the device layer has ever measured.
 *
 * **The tap that picks is the tap that asks.** There is no confirm step, the
 * way the harness chooser launches on the tap that names a harness. What
 * follows is drawn as an arrow in the line under the bar, not here: the switch
 * takes effect on the *next* turn, so a sheet that closed claiming the new
 * model would be saying something the harness has not said yet.
 */
import { dismissible, el } from './parts.js';
import type { HarnessModelSwitch } from '../model/types.js';
import type { ModelRow } from './types.js';

/** What the sheet says about a resident that has never named its model.
 *
 *  Two facts in one sentence, because they are answered by the same action:
 *  nothing has been reported, and for a session started before the last update
 *  nothing ever will be — this lives largely in the shim, and a deploy does not
 *  reach a resident already running. */
export const NOTHING_REPORTED = 'Unknown. Restart the session to see it.';

/** What a session that did not take the switch reads as. The usual cause is a
 *  session started before the last update, and a restart is what answers it. */
const DID_NOT_ANSWER = 'The session didn’t answer. Restart it, then try again.';

/** The outcome line, in the operator's words rather than the server's.
 *
 *  `null` where there is nothing to say. A switch the server took is drawn as
 *  the arrow under the bar and nowhere else — a banner repeating it would be
 *  furniture over a state the design deliberately keeps to one glyph.
 *
 *  Every other word gets a sentence of its own, the discipline the compact
 *  sheet's outcomes follow. A refusal's sentence is the server's own, printed
 *  and never recomposed: the control plane knows which of the two refusals this
 *  is — a model not on this resident's list, or a resident that named no list
 *  at all — and those are answered differently, one by restarting the session
 *  and one not. */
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
      // Whoever knew the reason wrote it: the control plane on a refusal, the
      // harness's own prose on a failure. Both say more than any word this app
      // would put in their place, and neither is this app's to paraphrase.
      return s.detail ?? `Failed (${s.result}).`;
    default:
      return `Failed (${s.result ?? 'unknown'}).`;
  }
}

/** Which tone the outcome reads as.
 *
 *  `busy` is informational and must not read as a failure: nothing was
 *  attempted, nothing was lost, and tapping again in a moment works. It is the
 *  same distinction the compact sheet draws, for the same reason. */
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
  /** What this resident reported it is running, from the one source both this
   *  sheet and the banner read — `reportedHarnessModel`. Passed in rather than
   *  taken off `row` here, so the fallback for a shim older than the row field
   *  cannot be applied on one screen and forgotten on the other. */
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
  // Only a tap on the dimmed area itself, never one that started inside the
  // sheet and bubbled out of it.
  wrap.addEventListener('click', (ev) => { if (ev.target === wrap) h.onCloseModelPicker(); });

  const sheet = el('div', { className: 'sheet' });
  sheet.setAttribute('data-model-sheet', v.modelId);
  sheet.setAttribute('role', 'dialog');
  sheet.setAttribute('aria-modal', 'true');
  sheet.appendChild(el('h3', {}, 'Model'));

  if (reported !== undefined && reported !== '') {
    // **Printed exactly as the harness said it**, with no mapping and no
    // interpretation. This line is what carries the current model on both
    // harnesses, and it is why the tick below can be honest about being
    // absent: one harness offers aliases and reports full ids, so its rows
    // are never ticked and this is the only thing that says what is running.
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
    // **Only where the two strings are equal.** Claude offers `opus` and
    // reports `claude-opus-5`, so no Claude row is ever ticked — that is
    // correct rather than missing. Matching them by prefix would be a guess
    // rendered as a confident claim about what the operator is paying for, and
    // one day it would tick the wrong row.
    if (reported !== undefined && name === reported) {
      btn.setAttribute('data-model-current', '');
      btn.setAttribute('aria-current', 'true');
      // The mark is a glyph as well as an attribute: an operator reads the
      // sheet, and a `data-` attribute is only visible to a test.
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
      // Only a red line can be put away, and only this switch: the next tap
      // signs a new nonce and its outcome shows again.
      const red = switchStatusClass(status) === 'is-halt';
      const key = `model:${v.modelId}:${status.nonce ?? `${status.state}:${status.result ?? ''}`}`;
      if (!red || dismissible(banner, key)) sheet.appendChild(banner);
    }
  }

  // The way out, in the plain `btn` every other sheet's dismiss wears. A modal
  // scrim with no dismiss control is a screen the operator is stuck on, and a
  // resident that offered no list has this as its only control.
  const no = el('button', { className: 'btn btn--wide' }, 'Not now') as HTMLButtonElement;
  no.setAttribute('data-model-sheet-no', '');
  no.addEventListener('click', () => h.onCloseModelPicker());
  sheet.appendChild(no);

  wrap.appendChild(sheet);
  return wrap;
}

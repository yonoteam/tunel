/**
 * Use a bottom sheet like the other pickers and the header's compact control.
 * It is easier to reach on a large phone than a menu under the banner and
 * reuses geometry already measured by the device tests.
 *
 * The sheet reuses the launch wheel, with its rows, order and band, so a
 * catalogue of a dozen models fits the sheet and is chosen the same way as at
 * launch. Scrolling a wheel only marks a row, so Switch confirms it, as Launch
 * here does. Show a pending arrow under the banner rather than claiming
 * success here: the switch takes effect on the next turn and is not confirmed
 * by the tap.
 */
import { dismissible, el, sheetWrap, withToneIcon } from './parts.js';
import { COMPACT_SHEET_SENTENCE, modelSheetLine } from '../model/server-words.js';
import { orderWheel, type WheelEntry } from '../model/launch-models.js';
import { mountWheel, type Wheel, type WheelView } from './model-wheel.js';
import type { HarnessModelSwitch } from '../model/types.js';
import type { HarnessModelEntry, ModelRow } from './types.js';

/** Restarting loads the deployed shim. A deploy does not update a running
 *  resident, whose older shim may not report its model. */
export const NOTHING_REPORTED = COMPACT_SHEET_SENTENCE.unknown;

/** Restarting can resolve a missing answer from an older running shim. */
const DID_NOT_ANSWER = 'No answer. Restart the resident, then try again.';

/** Pending and accepted requests use the banner arrow without another message.
 *  Preserve server refusal detail: an unlisted model requires another choice,
 *  while a resident with no reported model list may require a restart. */
export function switchStatusText(s: HarnessModelSwitch): string | null {
  if (s.state === 'pending') return null;
  if (s.state === 'unacknowledged') return DID_NOT_ANSWER;
  if (s.result === 'accepted') return null;
  if (s.result === 'unanswered') return DID_NOT_ANSWER;
  return modelSheetLine(s.result ?? '', s.detail ?? '');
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

/** A resident that predates names reports only ids, and each id is its own
 *  label then. */
function offeredEntries(row: ModelRow | undefined): readonly HarnessModelEntry[] {
  const named = row?.harness_model_entries;
  if (named !== undefined && named.length > 0) return named;
  return (row?.harness_models ?? []).map((id) => ({ id, label: id }));
}

/** Claude offers moving names such as `opus` and reports the id each resolves
 *  to, so an entry matches by `resolved` first and by `id` second. Require
 *  exact equality: prefix matching `opus` to `claude-opus-5` could mark the
 *  wrong paid model as running. */
function runningEntry(
  entries: readonly HarnessModelEntry[], reported: string | undefined,
): HarnessModelEntry | undefined {
  if (reported === undefined || reported === '') return undefined;
  return entries.find((e) => e.resolved === reported) ?? entries.find((e) => e.id === reported);
}

/** What one drawn sheet holds between redraws. The Switch closure reads the
 *  latest view and handlers, so a redraw never leaves it sending to an old one. */
interface Held {
  view: ModelSheetView;
  handlers: ModelSheetHandlers;
  readonly sheet: HTMLElement;
  readonly pick: HTMLElement;
  readonly go: HTMLButtonElement;
  readonly cancel: HTMLElement;
  wheel?: Wheel;
}

const held = new WeakMap<HTMLElement, Held>();

/** Draw the sheet into `host`, or patch the one already there. Patching keeps
 *  the wheel's node and scroll position, so a frame arriving while the operator
 *  scrolls does not move the band back to the running model. The sheet is in
 *  `host` before the wheel mounts: centring through `scrollTop` is ignored on
 *  nodes the browser has not laid out. */
export function drawModelSheet(host: HTMLElement, v: ModelSheetView, h: ModelSheetHandlers): HTMLElement {
  const existing = host.querySelector<HTMLElement>('[data-model-sheet-wrap]');
  const kept = existing !== null ? held.get(existing) : undefined;
  if (existing !== null && kept !== undefined && kept.view.modelId === v.modelId) {
    kept.view = v;
    kept.handlers = h;
    fill(kept);
    return existing;
  }
  const { wrap, state } = build(v, h);
  if (existing !== null) existing.replaceWith(wrap);
  else host.appendChild(wrap);
  held.set(wrap, state);
  fill(state);
  return wrap;
}

function build(v: ModelSheetView, h: ModelSheetHandlers): { wrap: HTMLElement; state: Held } {
  const wrap = sheetWrap('data-model-sheet-wrap', () => state.handlers.onCloseModelPicker());
  const sheet = el('div', { className: 'sheet' });
  sheet.setAttribute('data-model-sheet', v.modelId);
  sheet.setAttribute('role', 'dialog');
  sheet.setAttribute('aria-modal', 'true');
  sheet.appendChild(el('h3', {}, 'Model'));

  const pick = el('div');
  const go = el('button', { className: 'btn btn--wide btn--accent', type: 'button' } as Partial<HTMLButtonElement>,
    'Switch') as HTMLButtonElement;
  go.setAttribute('data-model-sheet-switch', '');
  // Keep an explicit dismiss button, styled like other sheets. A resident
  // without an offered list otherwise provides no control to exit the modal.
  const cancel = el('button', { className: 'btn btn--wide' }, 'Cancel') as HTMLButtonElement;
  cancel.setAttribute('data-model-sheet-no', '');
  sheet.appendChild(cancel);
  wrap.appendChild(sheet);

  const state: Held = { view: v, handlers: h, sheet, pick, go, cancel };
  cancel.addEventListener('click', () => state.handlers.onCloseModelPicker());
  // Read the band when Switch is pressed, including mid-scroll, as launch does.
  go.addEventListener('click', () => {
    const id = state.wheel?.centredId();
    if (id !== undefined) state.handlers.onSetHarnessModel(state.view.modelId, id);
  });
  return { wrap, state };
}

function fill(s: Held): void {
  const { reported, status } = s.view;
  const entries = offeredEntries(s.view.row);
  const running = runningEntry(entries, reported);

  s.sheet.querySelector(':scope > [data-model-sheet-line]')?.remove();
  s.sheet.querySelector(':scope > h3')!.after(nowLine(reported, running));

  if (entries.length === 0) {
    s.pick.remove();
    s.go.remove();
    s.pick.replaceChildren();
    delete s.wheel;
  } else {
    const view: WheelView = {
      ...orderWheel(entries.map(({ id, label }): WheelEntry => ({ id, label })), []),
      ...(running !== undefined ? { opening: running.id } : {}),
    };
    if (s.wheel !== undefined) s.wheel.update(view);
    else {
      s.cancel.before(s.pick, s.go);
      s.wheel = mountWheel(s.pick, view);
    }
  }

  s.sheet.querySelector(':scope > [data-model-status]')?.remove();
  const banner = status !== undefined ? statusBanner(s.view.modelId, status) : null;
  if (banner !== null) s.cancel.before(banner);
}

function nowLine(reported: string | undefined, running: HarnessModelEntry | undefined): HTMLElement {
  if (reported === undefined || reported === '') {
    const none = el('p', { className: 'hint' }, NOTHING_REPORTED);
    none.setAttribute('data-model-none', '');
    none.setAttribute('data-model-sheet-line', '');
    return none;
  }
  // Name the running model as the wheel does. Print the reported id verbatim
  // when no offered entry matches it, rather than guessing a name.
  const now = el('p', { className: 'hint' });
  now.setAttribute('data-model-sheet-line', '');
  now.appendChild(el('span', { className: 'model-now-label' }, 'now'));
  const value = el('span', { className: 'model-now' }, running?.label ?? reported);
  value.setAttribute('data-model-now', reported);
  now.append(' ', value);
  return now;
}

function statusBanner(modelId: string, status: HarnessModelSwitch): HTMLElement | null {
  const line = switchStatusText(status);
  if (line === null) return null;
  const banner = el('div', { className: `statusbanner ${switchStatusClass(status)}` });
  withToneIcon(banner);
  banner.setAttribute('data-model-status', status.state);
  if (status.result !== undefined) banner.setAttribute('data-model-result', status.result);
  banner.setAttribute('role', 'status');
  banner.appendChild(el('div', { className: 's-main' }, line));
  // Key dismissal by nonce so the next switch shows its outcome again.
  const red = switchStatusClass(status) === 'is-halt';
  const key = `model:${modelId}:${status.nonce ?? `${status.state}:${status.result ?? ''}`}`;
  return !red || dismissible(banner, key) ? banner : null;
}

import { noteDiagnosticAction } from '../diagnostics/sources.js';
import { el, statePill, shortDir, dismissible, message } from './parts.js';
import { thinkingGears } from './gears.js';
import { setSlideAvailable, slideToConfirm } from './slider.js';
import type { Handlers, StopStatus, ChatStatus } from './types.js';
import { offersPickUp } from '../model/state.js';
import {
  stopStatusText, stopBannerClass, resumeStatusText, resumeBannerClass, resumeBannerIcon, stopBannerIcon,
} from './session-status.js';
import { COMPOSER_MAX_ROWS, pathIcon, sendIcon, type SessionState } from './session-parts.js';
import { harnessBadgeText } from './list.js';
import { switchStatusText, switchStatusClass } from './model-sheet.js';

const SVG_NS = 'http://www.w3.org/2000/svg';

/** The composer uses the larger of the newline count and measured wrapped
 * lines, capped at `COMPOSER_MAX_ROWS`. Measure `scrollHeight` at one row.
 * Detached fields and jsdom provide no layout measurements, so use the newline count until
 * `fitComposer` runs after attachment. */
function growToFit(field: HTMLTextAreaElement): void {
  const typed = field.value.split('\n').length;
  field.rows = 1;
  let wrapped = 0;
  if (field.isConnected && field.scrollHeight > 0) {
    const style = getComputedStyle(field);
    const lineHeight = parseFloat(style.lineHeight);
    const padding = (parseFloat(style.paddingTop) || 0) + (parseFloat(style.paddingBottom) || 0);
    if (lineHeight > 0) wrapped = Math.round((field.scrollHeight - padding) / lineHeight);
  }
  field.rows = Math.min(Math.max(typed, wrapped, 1), COMPOSER_MAX_ROWS);
}

/** The composer is measured after attachment so a saved draft restored before
 * layout does not reopen at one row. */
export function fitComposer(shell: HTMLElement): void {
  const input = shell.querySelector('.composer [data-chat]') as HTMLTextAreaElement | null;
  if (input) growToFit(input);
}

/** Dispatch `input` so resizing, Send availability and draft reporting use
 * the field's existing listener. Bypassing it would retain sent text as a
 * draft and restore that text when the session reopens.
 * `restoreUndeliveredDraft` uses the same reporting path. */
function clearComposer(input: HTMLTextAreaElement): void {
  input.value = '';
  input.dispatchEvent(new Event('input', { bubbles: true }));
}

function rectIcon(className = 'i'): SVGElement {
  const svg = document.createElementNS(SVG_NS, 'svg');
  svg.setAttribute('class', className);
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('aria-hidden', 'true');
  const rect = document.createElementNS(SVG_NS, 'rect');
  rect.setAttribute('x', '6');
  rect.setAttribute('y', '6');
  rect.setAttribute('width', '12');
  rect.setAttribute('height', '12');
  rect.setAttribute('rx', '2');
  svg.appendChild(rect);
  return svg;
}
const stopIcon = () => rectIcon('i');
const playIcon = () => pathIcon(['M8 5v14l11-7z'], 'i');

/** The composer persists across mode changes to preserve text and focus. Read
 * `data-mode` at confirmation so a session stopped during typing receives a
 * resume prompt without rebuilding the control.
 *
 * Place Send below the field and require a slide: an accidental tap would
 * send unfinished text to a working resident, with no way to retract it. */
export function composer(shell: HTMLElement, modelId: string, h: Handlers, draft?: string): HTMLElement {
  const wrap = el('div', { className: 'composer' });
  const field = el('div', { className: 'field' });
  const input = el('textarea') as HTMLTextAreaElement;
  input.id = 'chat-message';
  input.name = 'chat-message';
  input.setAttribute('autocomplete', 'off');
  input.setAttribute('inputmode', 'text');
  input.setAttribute('autocorrect', 'on');
  input.setAttribute('autocapitalize', 'sentences');
  input.setAttribute('spellcheck', 'true');
  input.setAttribute('aria-label', 'Message');
  input.setAttribute('data-chat', '');
  input.rows = 1;
  if (draft) input.value = draft;
  growToFit(input);
  field.appendChild(input);
  const send = slideToConfirm({
    label: 'Send',
    className: 'slider--send',
    glyph: sendIcon,
    onConfirm: () => {
      if (shell.hasAttribute('data-dictation-state')) { refreshSendState(shell); return; }
      const text = input.value.trim();
      // Refresh availability for an empty gesture so the control visibly
      // reports why it cannot send.
      if (!text) { refreshSendState(shell); return; }
      // Clear chat before `onSend`: a disconnected send can synchronously
      // render a refusal and restore the words into the empty field.
      // Clearing afterward would erase that restoration. Resume prompts
      // clear after `onResume`.
      if (shell.getAttribute('data-mode') === 'stopped'
        && shell.getAttribute('data-execution-kind') !== 'native') {
        if (h.onResume(modelId, text)) {
          clearComposer(input);
          noteDiagnosticAction(shell.ownerDocument, 'send');
        }
        return;
      }
      clearComposer(input);
      if (shell.getAttribute('data-execution-kind') === 'native') {
        // The shell persists across activity refreshes. Read its current
        // generation at confirmation rather than capturing the generation
        // when the listener is built.
        const rawGeneration = shell.getAttribute('data-native-generation');
        const generation = rawGeneration === null ? undefined : Number(rawGeneration);
        h.onSend(modelId, text,
          generation !== undefined && Number.isSafeInteger(generation) && generation >= 0
            ? generation : undefined);
      }
      else h.onSend(modelId, text);
      noteDiagnosticAction(shell.ownerDocument, 'send');
    },
  });
  send.setAttribute('data-send', '');
  const dictate = el('button', { className: 'dictate-button' }) as HTMLButtonElement;
  dictate.type = 'button';
  dictate.setAttribute('data-dictate', '');
  dictate.setAttribute('data-handler', h.onDictationTap ? 'present' : 'absent');
  dictate.setAttribute('aria-label', 'Dictate');
  dictate.title = 'Dictate';
  const mic = document.createElementNS(SVG_NS, 'svg');
  mic.setAttribute('class', 'i');
  mic.setAttribute('viewBox', '0 0 24 24');
  mic.setAttribute('aria-hidden', 'true');
  const micPath = document.createElementNS(SVG_NS, 'path');
  micPath.setAttribute('d', 'M12 3a3 3 0 0 0-3 3v6a3 3 0 0 0 6 0V6a3 3 0 0 0-3-3zm-7 9a7 7 0 0 0 14 0M12 19v3M8 22h8');
  mic.appendChild(micPath);
  dictate.appendChild(mic);
  dictate.disabled = h.onDictationTap === undefined;
  const status = el('div', { className: 'dictation-status' });
  status.setAttribute('data-dictation-status', '');
  status.setAttribute('role', 'status');
  status.setAttribute('aria-live', 'polite');
  status.setAttribute('aria-atomic', 'true');
  const actions = el('div', { className: 'composer-actions' });
  actions.setAttribute('data-composer-actions', '');
  // Keep the live region in the existing 52px action row so CSS can overlay
  // the Send track without adding a flex row and composer gap, even when
  // empty.
  actions.append(send, dictate, status);
  // A tap starts and the next tap stops. Acting on pointerdown, which is
  // cancelled, keeps the focus and the keyboard on the message field.
  dictate.addEventListener('pointerdown', (event) => h.onDictationTap?.(modelId, {
    kind: 'composer', shell, input, button: dictate, status, refreshSendState: () => refreshSendState(shell),
  }, event));
  // Report drafts only through this listener, without requesting a render.
  // Rendering on each keystroke would rebuild the trace during scrolling.
  // Read the saved draft only when constructing a new composer.
  input.addEventListener('input', () => {
    growToFit(input);
    refreshSendState(shell);
    h.onDraftChanged(modelId, input.value);
  });
  // Absolute positioning keeps the gears from moving the conversation or
  // composer when shown. Build them hidden once, then update via
  // `refreshThinking`.
  wrap.append(thinkingGears(), field, actions);
  return wrap;
}

/** Read availability from the DOM so input events between renders use the
 * current field and pending-resume state. Block empty text, disabled native
 * input, dictation and duplicate resumes, which would send another signed
 * nonce.
 *
 * The slider is not a native button. Its pointer and keyboard paths both
 * read `aria-disabled`, so publish availability there. */
export function refreshSendState(shell: HTMLElement): void {
  const input = shell.querySelector('[data-chat]') as HTMLTextAreaElement;
  const send = shell.querySelector('[data-send]') as HTMLElement;
  const pickUp = shell.querySelector('[data-pick-up]') as HTMLButtonElement | null;
  const blocked = input.disabled || shell.hasAttribute('data-dictation-state')
    || (pickUp?.disabled ?? false) || input.value.trim().length === 0;
  setSlideAvailable(send, !blocked);
}

/** Restore undelivered text once per nonce, only into an empty field. A new
 * resident's shim may not yet have connected when launch is acknowledged, so
 * a send can fail during startup. Repeated renders must not refill a field
 * the operator deliberately emptied or overwrite a newer draft.
 *
 * Called during `renderSession`: the dispatched `input` writes draft state
 * via `Handlers.onDraftChanged`. Every assignment to `appState` in `app.ts`
 * must read the live binding at assignment time. Assigning a snapshot
 * captured before `rerender()` would overwrite this mid-render update,
 * leaving the undelivered message absent when the session reopens on the
 * phone. The handler must not request a render, which would re-enter a
 * partially refreshed screen. See the contract on `Handlers.onDraftChanged` in
 * `views/types.ts`. */
export function restoreUndeliveredDraft(shell: HTMLElement, chat: ChatStatus | null): void {
  // Unknown delivery may mean the message arrived, so do not restore it for
  // resending. Return before marking the nonce so a later undelivered
  // receipt for that nonce can still restore the text.
  if (!chat || chat.unknown) return;
  const input = shell.querySelector('[data-chat]') as HTMLTextAreaElement;
  if (input.getAttribute('data-restored-nonce') === chat.nonce) return;
  input.setAttribute('data-restored-nonce', chat.nonce);
  if (input.value !== '') return;
  input.value = chat.text;
  // Use the existing listener for resizing, availability and draft
  // reporting.
  input.dispatchEvent(new Event('input', { bubbles: true }));
}

/** The halt bar requires a slide because an accidental touch must not stop a
 * working resident. */
export function haltBar(modelId: string, h: Handlers): HTMLElement {
  const bar = el('div', { className: 'haltbar' });
  const stop = slideToConfirm({
    label: 'Stop',
    className: 'slider--halt',
    glyph: stopIcon,
    onConfirm: () => h.onStop(modelId),
  });
  stop.setAttribute('data-stop', '');
  bar.appendChild(stop);
  return bar;
}

/** Offer Pick up without a disabled Remove placeholder. Session removal has
 * its own header control. */
export function pickUpBar(modelId: string, h: Handlers, shell: HTMLElement): HTMLElement {
  const bar = el('div', { className: 'haltbar' });
  const btn = el('button', { className: 'btn btn--tall btn--wide btn--accent-outline' }) as HTMLButtonElement;
  btn.setAttribute('data-pick-up', '');
  const label = el('span');
  label.style.display = 'flex';
  label.style.alignItems = 'center';
  label.style.gap = '7px';
  label.style.fontWeight = '700';
  label.appendChild(playIcon());
  label.appendChild(document.createTextNode(' Pick up'));
  btn.appendChild(label);
  // Pick up permits an empty prompt. Clear supplied text afterward so a
  // prompt passed to `onResume` is not displayed as unsent.
  btn.addEventListener('click', () => {
    const input = shell.querySelector('[data-chat]') as HTMLTextAreaElement;
    const text = input.value.trim();
    if (h.onResume(modelId, text || undefined)) clearComposer(input);
  });
  bar.appendChild(btn);
  return bar;
}

function nativeActionBar(modelId: string, state: SessionState, h: Handlers): HTMLElement {
  const native = state.native!;
  const bar = el('div', { className: 'native-actionbar' });
  const generation = native.nativeGeneration;
  const cancellation = native.cancellation;
  const localPending = cancellation !== undefined
    && cancellation.nativeGeneration === generation && cancellation.state === 'pending';
  if (native.cooperativeCancelMeasured && generation !== undefined && h.onCancelNative
    && (native.controls.cancellation === 'enabled' || native.controls.cancellation === 'pending')) {
    const adapterPending = native.controls.cancellation === 'pending';
    const pending = localPending || adapterPending;
    // A slide, as for Stop: an accidental touch must not cancel a sub-agent.
    // The slider checks availability itself before confirming.
    const cancel = slideToConfirm({
      label: pending ? 'Cancellation pending' : 'Cancel',
      className: 'slider--halt',
      onConfirm: () => h.onCancelNative!(modelId, generation),
    });
    cancel.setAttribute('data-cancel-native', modelId);
    cancel.setAttribute('aria-label', pending
      ? `Cancellation pending for ${modelId}` : `Cancel ${modelId}`);
    setSlideAvailable(cancel, !pending && native.controls.cancellation === 'enabled');
    bar.appendChild(cancel);
  }

  let statusText: string | undefined;
  if (cancellation !== undefined && cancellation.nativeGeneration === generation) {
    if (cancellation.state === 'pending') {
      statusText = 'Cancelling…';
    } else if (cancellation.state === 'unacknowledged') {
      statusText = 'No answer. It may still be running.';
    } else {
      // Harness acceptance confirms the cancellation request, not that the
      // work has ended.
      statusText = 'Cancel sent. May still be running.';
    }
  } else if (native.nativeState === 'cancelling') {
    statusText = 'Cancelling…';
  }
  if (statusText) {
    const state = cancellation?.state ?? 'adapter-pending';
    if (state === 'unacknowledged') {
      // No answer is a failure the operator should see and dismiss: the red message.
      const red = message('halt', statusText);
      red.setAttribute('data-native-cancel-status', state);
      const kept = dismissible(red, `native-cancel:${generation}`);
      if (kept) bar.appendChild(kept);
    } else {
      const status = el('div', { className: 'native-cancel-status' }, statusText);
      status.setAttribute('data-native-cancel-status', state);
      status.setAttribute('role', 'status');
      bar.appendChild(status);
    }
  }

  if (!native.owner) {
    const limitation = el('div', { className: 'native-owner-limitation' },
      'Stop is not available here.');
    limitation.setAttribute('data-native-owner-stop-limitation', '');
    bar.appendChild(limitation);
    return bar;
  }

  const label = native.owner.scope === 'owner-unit'
    ? `Stop ${native.owner.name} and its sub-agents`
    : `Stop ${native.owner.name}`;
  const stop = slideToConfirm({
    label, className: 'slider--halt', glyph: stopIcon,
    onConfirm: () => h.onStop(native.owner!.id),
  });
  stop.setAttribute('data-native-owner-stop', '');
  stop.setAttribute('data-stop-owner-id', native.owner.id);
  bar.appendChild(stop);
  if (native.owner.scope !== 'owner-unit') {
    const caveat = el('small', { className: 'native-stop-caveat' }, 'May keep running.');
    caveat.setAttribute('data-native-stop-scope', native.owner.scope);
    bar.appendChild(caveat);
  }
  return bar;
}

/** The Stop request status refreshes in its own slot so the trace and composer
 * remain usable without rebuilding either. */
export function refreshStopSlot(shell: HTMLElement, stop: StopStatus | null): void {
  const slot = shell.querySelector('.stop-slot') as HTMLElement;
  slot.replaceChildren();
  if (!stop) return;
  const line = el('div', { className: `statusbanner ${stopBannerClass(stop)}` });
  line.setAttribute('data-stop-status', stop.state);
  if (stop.result) line.setAttribute('data-stop-result', stop.result);
  line.setAttribute('role', 'status');
  line.appendChild(stopBannerIcon(stop));
  line.appendChild(el('div', { className: 's-main' }, stopStatusText(stop)));
  // Dismiss only failure banners, keyed by nonce so dismissing this Stop
  // does not hide the next. Pending and success banners have no dismiss
  // control.
  if (stopBannerClass(stop) === 'is-halt'
    && !dismissible(line, `stop:${stop.nonce ?? `${stop.state}:${stop.result ?? ''}`}`)) return;
  slot.appendChild(line);
}

/** Resume status refreshes in both session modes, independently of Stop. A
 * `resumed` acknowledgement can arrive while the row still says stopped.
 *
 * Acknowledgements and activity maps are published independently. A running
 * row can predate the acknowledgement, so the renderer must not retire
 * success from the row state. The model retains success through this render
 * and clears it only after a subsequent valid models snapshot. Pending,
 * unacknowledged and refused results remain until another action supersedes
 * them. */
export function refreshResumeSlot(shell: HTMLElement, state: SessionState): void {
  const slot = shell.querySelector('.resume-slot') as HTMLElement;
  slot.replaceChildren();
  const resume = state.resume;
  if (!resume) return;
  const line = el('div', { className: `statusbanner ${resumeBannerClass(resume)}` });
  line.setAttribute('data-resume-status', resume.state);
  if (resume.result) line.setAttribute('data-resume-result', resume.result);
  line.setAttribute('role', 'status');
  line.appendChild(resumeBannerIcon(resume));
  line.appendChild(el('div', { className: 's-main' }, resumeStatusText(resume)));
  if (resumeBannerClass(resume) === 'is-halt'
    && !dismissible(line, `resume:${resume.nonce ?? `${resume.state}:${resume.result ?? ''}`}`)) return;
  slot.appendChild(line);
}

/** The outcome of a model switch, drawn under the resume line so it is seen
 * without reopening the sheet. A refusal is red with a dismissal shared with
 * the sheet's own line; busy is grey, has none, and is timed by the app. */
export function refreshModelSwitchSlot(shell: HTMLElement, modelId: string, state: SessionState): void {
  const slot = shell.querySelector('.model-switch-slot') as HTMLElement;
  slot.replaceChildren();
  const sw = state.harnessModelSwitch;
  if (!sw) return;
  const text = switchStatusText(sw);
  if (text === null) return;
  const tone = switchStatusClass(sw);
  const line = message(tone === 'is-halt' ? 'halt' : 'pending', text);
  line.setAttribute('data-model-switch', sw.state);
  if (sw.result !== undefined) line.setAttribute('data-model-switch-result', sw.result);
  if (tone === 'is-halt'
    && !dismissible(line, `model:${modelId}:${sw.nonce ?? `${sw.state}:${sw.result ?? ''}`}`)) return;
  slot.appendChild(line);
}

/** For an independent resident, choose the halt bar or Pick-up bar from its
 * lifecycle state. Every state, including `handed-off`, maps to exactly one
 * bar. Rebuild only when the offered control changes. The states
 * `running`, `starting`, `handing-off` and `unreachable` all offer Stop:
 * rebuilding on a mode change between them would interrupt an active slide
 * without changing the action. */
export function refreshActionSlot(
  shell: HTMLElement, modelId: string, state: SessionState, h: Handlers,
): void {
  const slot = shell.querySelector('.action-slot') as HTMLElement;
  if (state.native) {
    const native = state.native;
    const key = JSON.stringify([
      'native', native.nativeGeneration ?? null, native.nativeState ?? null,
      native.controls.cancellation, native.cooperativeCancelMeasured,
      native.cancellation?.nonce ?? null, native.cancellation?.state ?? null,
      native.cancellation?.result ?? null, native.owner?.id ?? null, native.owner?.scope ?? null,
    ]);
    if (slot.getAttribute('data-for') !== key) {
      slot.setAttribute('data-for', key);
      slot.replaceChildren(nativeActionBar(modelId, state, h));
    }
    const cancel = slot.querySelector('[data-cancel-native]') as HTMLElement | null;
    if (cancel) {
      const localPending = native.cancellation !== undefined
        && native.cancellation.nativeGeneration === native.nativeGeneration
        && native.cancellation.state === 'pending';
      setSlideAvailable(cancel, !localPending && native.controls.cancellation === 'enabled');
    }
    return;
  }
  const offersPick = offersPickUp(state.stateWord);
  const offer = offersPick ? 'pick-up' : 'stop';
  if (slot.getAttribute('data-for') !== offer) {
    slot.setAttribute('data-for', offer);
    slot.replaceChildren();
    slot.appendChild(offersPick ? pickUpBar(modelId, h, shell) : haltBar(modelId, h));
  }
  // Refresh even when the bar is reused: a pending resume must disable
  // another Pick up even if the session mode has not changed.
  const pickUp = shell.querySelector('[data-pick-up]') as HTMLButtonElement | null;
  if (pickUp) pickUp.disabled = state.resume?.state === 'pending';
}

/** Patch persistent nodes across mode changes. Dim stopped history through
 * `.trace-tail--settled` without replacing the tail or composer. */
export function applyMode(shell: HTMLElement, state: SessionState): void {
  const stopped = state.mode === 'stopped';
  const tail = shell.querySelector('.trace-tail') as HTMLElement;
  tail.classList.toggle('trace-tail--settled', stopped);
  const input = shell.querySelector('[data-chat]') as HTMLTextAreaElement;
  const nativeReadOnly = state.native !== undefined && !state.native.controls.directInput;
  input.disabled = nativeReadOnly;
  const dictate = shell.querySelector('[data-dictate]') as HTMLButtonElement | null;
  if (dictate) dictate.disabled = nativeReadOnly || dictate.getAttribute('data-handler') === 'absent';
  input.placeholder = nativeReadOnly ? 'Read-only' : 'Message the model…';
  refreshSendState(shell);
  // Keep the Send label in every mode. Pick up already names the stopped
  // session's resume action, while Send still submits the typed text.
}

/** Stop and Pick up already distinguish `running` from `stopped`. Add a pill
 * for `starting`, `handing-off`, `handed-off` and other states those actions
 * cannot distinguish.
 *
 * Also show `stopping` over `running`: the unchanged Stop slider cannot
 * report an active kill. Use the same flag as the list row so both screens
 * show the same stopping status. */
export function refreshStatePill(shell: HTMLElement, state: SessionState): void {
  const slot = shell.querySelector('.state-slot') as HTMLElement;
  slot.replaceChildren();
  if (state.stopping === true
    || (state.stateWord !== 'running' && state.stateWord !== 'stopped')) {
    slot.appendChild(statePill(state.stateWord, state.stopping));
  }
}

/** The header shows folder and model once instead of on every turn. The
 * harness model may be absent until the first reply, so show the folder
 * while waiting for it. */
export function refreshSessionContext(shell: HTMLElement, state: SessionState): void {
  const ctx = shell.querySelector('[data-session-context]') as HTMLElement;
  const parts: string[] = [];
  if (state.dir) parts.push(shortDir(state.dir));
  // The model name does not identify its provider. Reuse the Ollama badge
  // wording.
  if (state.provider !== undefined) parts.push(harnessBadgeText(state.harness ?? 'codex', state.provider));
  // Use an arrow for a pending switch because it applies on the next turn,
  // without an operation to track with a spinner. `pendingHarnessModel`
  // clears the target when the reported model differs from the model at
  // selection time.
  //
  // Without a reported model, show only the arrow and target. Showing the
  // target alone would claim the resident is already running it.
  if (state.switchingTo) {
    parts.push(state.harnessModel ? `${state.harnessModel} → ${state.switchingTo}` : `→ ${state.switchingTo}`);
  } else if (state.harnessModel) {
    parts.push(state.harnessModel);
  }
  ctx.textContent = parts.join(' · ');
  // Expose the pending target separately so tests can check state without
  // parsing a combined folder/model label.
  if (state.switchingTo) ctx.setAttribute('data-harness-model-pending', state.switchingTo);
  else ctx.removeAttribute('data-harness-model-pending');
  // The full path is a desktop tooltip. Phones cannot reveal it, so the
  // shortened visible path must be sufficient on its own.
  if (state.dir) ctx.setAttribute('title', state.dir);
}

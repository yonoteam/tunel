import { el, statePill, shortDir, dismissible } from './parts.js';
import { thinkingGears } from './gears.js';
import { slideToConfirm } from './slider.js';
import type { Handlers, StopStatus, ChatStatus } from './types.js';
import { offersPickUp } from '../state.js';
import {
  stopStatusText, stopBannerClass, resumeStatusText, resumeBannerClass, resumeBannerIcon, stopBannerIcon,
} from './session-status.js';
import { COMPOSER_MAX_ROWS, pathIcon, sendIcon, type SessionState } from './session-parts.js';
import { harnessBadgeText } from './list.js';

const SVG_NS = 'http://www.w3.org/2000/svg';

/** Sets the field's height from its content, without re-rendering anything.
 *
 *  The height is the larger of two counts, capped at `COMPOSER_MAX_ROWS`: the
 *  newlines typed, and the lines the text wraps to. The newline count needs no
 *  layout, so it is what jsdom (which reports zero for every measurement) can
 *  assert; the wrapped count is read from `scrollHeight` with the field held at
 *  one row, and is zero when the field is detached or the engine measures
 *  nothing. A field that is built before it is in the document therefore
 *  starts at its newline count, and `fitComposer` measures it again once it is. */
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

/** Sizes the shell's message box again, for use once the shell is in the
 *  document: a saved draft is written into the field before it can be
 *  measured, so it would otherwise reopen one line tall. */
export function fitComposer(shell: HTMLElement): void {
  const input = shell.querySelector('.composer [data-chat]') as HTMLTextAreaElement | null;
  if (input) growToFit(input);
}

/** Empties the field and lets the field's own `input` listener do the rest —
 *  resize it, recompute Send's availability, and report the new (empty) draft.
 *
 *  Dispatching rather than calling those three directly is what keeps the
 *  composer's value reported from exactly one place. A clear that went round
 *  the listener would leave the text that has just been sent recorded as a
 *  draft, and it would come back into the field the next time this session's
 *  shell was built. `restoreUndeliveredDraft` below writes to the field the
 *  same way, and for the same reason. */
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

/** The composer, built once per model and kept across mode flips.
 *
 *  Which handler Send calls is read from the shell's `data-mode` at the
 *  gesture, not captured when the control is built: a session stopped
 *  underneath a half-typed message must send it as a resume prompt, and the
 *  alternative — rebuilding the composer to rewire it — is the defect this
 *  whole screen exists to avoid.
 *
 *  Send sits *below* the field rather than inline beside it, and is slid
 *  rather than tapped. This phone is mostly read; the cost of one brushed
 *  Send — a half-typed line in a working resident's stdin, with nothing that
 *  can take it back — outweighs the friction of a swipe per message. */
export function composer(shell: HTMLElement, modelId: string, h: Handlers, draft?: string): HTMLElement {
  const wrap = el('div', { className: 'composer' });
  const field = el('div', { className: 'field' });
  const input = el('textarea') as HTMLTextAreaElement;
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
      // Nothing to send is not an error, just not yet actionable — the control
      // reads that state directly rather than the empty gesture doing nothing
      // observable, which is the folder picker's silent no-op.
      if (!text) { refreshSendState(shell); return; }
      // A resume prompt is cleared after its handler, as it always was. A
      // chat is cleared *before* `onSend`: one sent with no link is marked
      // undelivered and redrawn inside that handler, and the redraw gives the
      // words back through `restoreUndeliveredDraft` only into an empty field.
      // Cleared afterwards, they would be taken away again the moment they
      // were restored.
      if (shell.getAttribute('data-mode') === 'stopped'
        && shell.getAttribute('data-execution-kind') !== 'native') {
        h.onResume(modelId, text);
        clearComposer(input);
        return;
      }
      clearComposer(input);
      if (shell.getAttribute('data-execution-kind') === 'native') {
        // The shell is intentionally stable across activity refreshes, so the
        // generation comes from its per-render attribute at tap time rather
        // than from this listener's creation-time closure.
        const rawGeneration = shell.getAttribute('data-native-generation');
        const generation = rawGeneration === null ? undefined : Number(rawGeneration);
        h.onSend(modelId, text,
          generation !== undefined && Number.isSafeInteger(generation) && generation >= 0
            ? generation : undefined);
      }
      else h.onSend(modelId, text);
    },
  });
  send.setAttribute('data-send', '');
  const dictate = el('button', { className: 'dictate-button' }) as HTMLButtonElement;
  dictate.type = 'button';
  dictate.setAttribute('data-dictate', '');
  dictate.setAttribute('data-handler', h.onDictationPointerDown ? 'present' : 'absent');
  dictate.setAttribute('aria-label', 'Hold to dictate');
  dictate.title = 'Hold to dictate';
  // Target geometry remains honest while an old service-worker shell is
  // replaced by the build containing the matching stylesheet.
  dictate.style.width = '52px';
  dictate.style.height = '52px';
  const mic = document.createElementNS(SVG_NS, 'svg');
  mic.setAttribute('class', 'i');
  mic.setAttribute('viewBox', '0 0 24 24');
  mic.setAttribute('aria-hidden', 'true');
  const micPath = document.createElementNS(SVG_NS, 'path');
  micPath.setAttribute('d', 'M12 3a3 3 0 0 0-3 3v6a3 3 0 0 0 6 0V6a3 3 0 0 0-3-3zm-7 9a7 7 0 0 0 14 0M12 19v3M8 22h8');
  mic.appendChild(micPath);
  dictate.appendChild(mic);
  dictate.disabled = h.onDictationPointerDown === undefined;
  const status = el('div', { className: 'dictation-status' });
  status.setAttribute('data-dictation-status', '');
  status.setAttribute('role', 'status');
  status.setAttribute('aria-live', 'polite');
  status.setAttribute('aria-atomic', 'true');
  const actions = el('div', { className: 'composer-actions' });
  actions.setAttribute('data-composer-actions', '');
  // The live region belongs to the existing 52px action row. Keeping it here
  // lets the stylesheet overlay it on the Send track instead of charging the
  // session column another flex row (and another composer gap), including
  // while its text is empty.
  actions.append(send, dictate, status);
  dictate.addEventListener('pointerdown', (event) => h.onDictationPointerDown?.(modelId, {
    shell, input, button: dictate, status, refreshSendState: () => refreshSendState(shell),
  }, event));
  // The composer reporting its own value is what replaced render scraping it
  // out of this node. It is deliberately the *only* thing here that touches
  // app state, and it asks for no redraw: a keystroke that redrew the screen
  // would rebuild the trace tail under the reader's thumb on every letter, and
  // the draft is read back only where a composer is built fresh anyway.
  input.addEventListener('input', () => {
    growToFit(input);
    refreshSendState(shell);
    h.onDraftChanged(modelId, input.value);
  });
  // The thinking gears ride the composer's top-right corner, absolutely, so
  // showing and hiding them never moves the conversation or the box. Built
  // once with the composer, hidden; `refreshThinking` (session.ts) says when.
  wrap.append(thinkingGears(), field, actions);
  return wrap;
}

/** Send's availability, recomputed from what is on the screen right now.
 *
 *  Two independent reasons to be unavailable: nothing typed, and — in stopped
 *  mode — a resume already in flight, since a second one would mint another
 *  nonce and send another signed frame. Read off the DOM rather than from
 *  `state` so the `input` listener, which fires between renders, can reach
 *  the same rule.
 *
 *  Carried on `aria-disabled` rather than `disabled`, which does not exist on
 *  the element a slide-to-confirm is built from. The slider reads that same
 *  attribute at the gesture and at the keyboard, so this stays the one place
 *  that decides. */
export function refreshSendState(shell: HTMLElement): void {
  const input = shell.querySelector('[data-chat]') as HTMLTextAreaElement;
  const send = shell.querySelector('[data-send]') as HTMLElement;
  const pickUp = shell.querySelector('[data-pick-up]') as HTMLButtonElement | null;
  const blocked = input.disabled || shell.hasAttribute('data-dictation-state')
    || (pickUp?.disabled ?? false) || input.value.trim().length === 0;
  send.setAttribute('aria-disabled', String(blocked));
  send.classList.toggle('is-disabled', blocked);
}

/** Gives the operator their words back when a send comes back undelivered,
 *  rather than leaving the composer empty with the only surviving copy sitting
 *  in the failed-delivery bubble above it — the worst thing this screen could
 *  do to someone typing on a phone, worse than the refusal itself, which at
 *  least tells the truth. A resident launched from the app can be told "not
 *  connected" for a real stretch after it starts (its shim has not necessarily
 *  dialled back in to the control plane the instant the launch is
 *  acknowledged), so this is not a rare edge.
 *
 *  Restored exactly once per failure, tracked by the ack's own nonce on the
 *  field itself (`data-restored-nonce`) rather than by the field being empty:
 *  `state.chat` keeps naming the same failure on every render until the next
 *  send retires it, and a field the operator has since emptied on purpose —
 *  to type something else, or nothing at all — must not be refilled behind
 *  their thumb. Only written into an empty field for the same reason in
 *  reverse: a draft already in progress for a different message must not be
 *  overwritten by an older refusal.
 *
 *  Called from inside `renderSession` (`session.ts`), so this writes `chat`
 *  state — through the field's own `input` listener, which calls
 *  `Handlers.onDraftChanged` — while a render is still in progress. That is
 *  safe today for one reason, and it is a property of `app.ts` as a whole,
 *  not of this function: every assignment to `appState` there reads the live
 *  binding at the moment of assignment rather than a snapshot captured before
 *  `rerender()` was called, so a write landing mid-render is not clobbered
 *  when the handler that started the render finishes and assigns its own
 *  `next`. See the invariant spelled out on `Handlers.onDraftChanged` in
 *  `views/types.ts`. If that ever stops holding — or if `onDraftChanged`
 *  grows a call to `rerender()` — a restored draft can be silently lost, and
 *  the only symptom is a phone whose undelivered message was not there when
 *  the session was reopened. */
export function restoreUndeliveredDraft(shell: HTMLElement, chat: ChatStatus | null): void {
  // A message whose delivery is unknown may have arrived, so its words are not
  // offered again. Returning before the nonce is marked lets a later receipt
  // that says not delivered, under the same nonce, still give them back.
  if (!chat || chat.unknown) return;
  const input = shell.querySelector('[data-chat]') as HTMLTextAreaElement;
  if (input.getAttribute('data-restored-nonce') === chat.nonce) return;
  input.setAttribute('data-restored-nonce', chat.nonce);
  if (input.value !== '') return;
  input.value = chat.text;
  // Reuses the field's own `input` listener (growToFit, refreshSendState)
  // rather than duplicating what it does.
  input.dispatchEvent(new Event('input', { bubbles: true }));
}

/** The one halt control a running session offers, slid rather than tapped for
 *  the same reason Send is: it ends a resident mid-work and a brush of the
 *  screen must not be able to. The relaunch Interrupt used to do implicitly is
 *  now a separate, operator-timed action, which is why the caption says what a
 *  stop here does NOT foreclose. */
export function haltBar(modelId: string, h: Handlers): HTMLElement {
  const bar = el('div', { className: 'haltbar' });
  const stop = slideToConfirm({
    label: 'Stop',
    caption: 'you can pick it up again',
    className: 'slider--halt',
    glyph: stopIcon,
    onConfirm: () => h.onStop(modelId),
  });
  stop.setAttribute('data-stop', '');
  bar.appendChild(stop);
  return bar;
}

/** What a stopped session offers instead: somewhere to return to rather than
 *  a dead end. Its neighbour slot — Remove — stays empty: that control lands
 *  in a later stage, and a disabled placeholder for work that does not exist
 *  yet would only mislead. */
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
  btn.appendChild(el('small', {}, 'resumes where it stopped'));
  // A message is optional here: Pick up with nothing typed still resumes the
  // session, which is why this reads the field rather than requiring it.
  // Cleared afterwards the same way Send is — text that was just handed to
  // onResume must not linger in the field as if unsent.
  btn.addEventListener('click', () => {
    const input = shell.querySelector('[data-chat]') as HTMLTextAreaElement;
    const text = input.value.trim();
    h.onResume(modelId, text || undefined);
    clearComposer(input);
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
    const cancel = el('button', { className: 'btn btn--tall btn--wide' },
      localPending || adapterPending ? 'Cancellation pending' : 'Cancel native work') as HTMLButtonElement;
    cancel.setAttribute('data-cancel-native', modelId);
    cancel.setAttribute('aria-label', localPending || adapterPending
      ? `Cancellation pending for ${modelId}` : `Cancel native work for ${modelId}`);
    cancel.disabled = localPending || adapterPending || native.controls.cancellation !== 'enabled';
    cancel.addEventListener('click', () => {
      if (!cancel.disabled) h.onCancelNative!(modelId, generation);
    });
    bar.appendChild(cancel);
  }

  let statusText: string | undefined;
  if (cancellation !== undefined && cancellation.nativeGeneration === generation) {
    if (cancellation.state === 'pending') {
      statusText = 'Cancelling…';
    } else if (cancellation.state === 'unacknowledged') {
      statusText = 'No answer — may still be running.';
    } else {
      // Received is not stopped: the harness took the request, and nothing
      // here has seen the work end.
      statusText = `Cancel received (${cancellation.result ?? 'unknown'}). May still be running.`;
    }
  } else if (native.nativeState === 'cancelling') {
    statusText = 'Cancelling…';
  }
  if (statusText) {
    const status = el('div', { className: 'native-cancel-status' }, statusText);
    status.setAttribute('data-native-cancel-status', cancellation?.state ?? 'adapter-pending');
    status.setAttribute('role', 'status');
    bar.appendChild(status);
  }

  if (!native.owner) {
    const limitation = el('div', { className: 'native-owner-limitation' },
      'Hard Stop is unavailable because the execution owner could not be verified. The native task may continue remotely.');
    limitation.setAttribute('data-native-owner-stop-limitation', '');
    bar.appendChild(limitation);
    return bar;
  }

  const label = native.owner.scope === 'owner-unit'
    ? `Stop ${native.owner.name} and its native agents.`
    : `Stop ${native.owner.name}`;
  const stop = slideToConfirm({
    label, className: 'slider--halt', glyph: stopIcon,
    onConfirm: () => h.onStop(native.owner!.id),
  });
  stop.setAttribute('data-native-owner-stop', '');
  stop.setAttribute('data-stop-owner-id', native.owner.id);
  bar.appendChild(stop);
  if (native.owner.scope !== 'owner-unit') {
    const caveat = el('small', { className: 'native-stop-caveat' }, 'The native task may continue remotely.');
    caveat.setAttribute('data-native-stop-scope', native.owner.scope);
    bar.appendChild(caveat);
  }
  return bar;
}

/** A status about a request, not a modal over it — the trace and the composer
 *  stay live underneath. Its own slot so the outcome can change without
 *  rebuilding anything around it. */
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
  // Only a red banner can be put away, and only for this stop: the next one
  // is a new nonce and shows again. A green or grey one is not offered the
  // control — the approved rule is red and yellow messages.
  if (stopBannerClass(stop) === 'is-halt'
    && !dismissible(line, `stop:${stop.nonce ?? `${stop.state}:${stop.result ?? ''}`}`)) return;
  slot.appendChild(line);
}

/** What became of Pick up — pending the moment it is tapped, then whatever the
 *  control plane answered. Its own slot rather than folded into the stop
 *  banner above, because a resume is not a stop; and refreshed in both modes,
 *  since the answer that matters most ("Resumed") arrives while the screen is
 *  still the stopped one and used to vanish with it.
 *
 *  This renderer draws the status the model hands it; it cannot retire a
 *  successful ack from the row's current state. The ack and activity map are
 *  independent publications, so even a running row can predate the ack. The
 *  app model holds the success through this render and retires it only after
 *  a subsequent valid models snapshot. Pending, unacknowledged and refused
 *  results remain until a later action supersedes them. */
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
  // As for a stop: a red banner, keyed by this pick-up's nonce.
  if (resumeBannerClass(resume) === 'is-halt'
    && !dismissible(line, `resume:${resume.nonce ?? `${resume.state}:${resume.result ?? ''}`}`)) return;
  slot.appendChild(line);
}

/** The halt bar for a live session, the Pick-up bar for a resting one —
 *  decided from the row's own state word so all six states land on exactly
 *  one of the two, `handed-off` included.
 *
 *  Rebuilt only when the offered control itself would change, not when
 *  `state.mode` does: `running`, `starting`, `handing-off` and `unreachable`
 *  all offer Stop, and keying the rebuild on `mode` would tear the slider out
 *  from under the operator's thumb the moment a live session settled from
 *  `running` into `unreachable` between two frames, even though the control
 *  shown is identical before and after. */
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
    const cancel = slot.querySelector('[data-cancel-native]') as HTMLButtonElement | null;
    if (cancel) {
      const localPending = native.cancellation !== undefined
        && native.cancellation.nativeGeneration === native.nativeGeneration
        && native.cancellation.state === 'pending';
      cancel.disabled = localPending || native.controls.cancellation !== 'enabled';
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
  // Set on every call, not only when the bar is built: `resume` moves from
  // pending to settled without the mode changing, and a resume in flight must
  // not be fireable twice.
  const pickUp = shell.querySelector('[data-pick-up]') as HTMLButtonElement | null;
  if (pickUp) pickUp.disabled = state.resume?.state === 'pending';
}

/** What the mode changes about the parts that are never rebuilt.
 *
 *  A stopped trace is settled history rather than a conversation in progress,
 *  and the dimming (`.trace-tail--settled`, in app.css) is the visual cue.
 *  That is an attribute of a node that outlives the flip, so it is set
 *  rather than built. The composer's placeholder is set here too, but it no
 *  longer varies by mode — see below. */
export function applyMode(shell: HTMLElement, state: SessionState): void {
  const stopped = state.mode === 'stopped';
  const tail = shell.querySelector('.trace-tail') as HTMLElement;
  tail.classList.toggle('trace-tail--settled', stopped);
  const input = shell.querySelector('[data-chat]') as HTMLTextAreaElement;
  const nativeReadOnly = state.native !== undefined && !state.native.controls.directInput;
  input.disabled = nativeReadOnly;
  const dictate = shell.querySelector('[data-dictate]') as HTMLButtonElement | null;
  if (dictate) dictate.disabled = nativeReadOnly || dictate.getAttribute('data-handler') === 'absent';
  input.placeholder = nativeReadOnly ? 'No measured direct-input route' : 'Message the model…';
  refreshSendState(shell);
  // The slider keeps saying Send in every mode. A stopped session already has
  // a Pick up button directly below it that names the mode's action; the
  // slider's own job — send this text — has not changed, so renaming it too
  // would say the same thing twice.
}

/** The state pill, shown only where the action slot's own live-vs-down split
 *  cannot say enough on its own. Stop and Pick up already distinguish live
 *  from down; this fills in the nuance within each side that the control
 *  can't — `starting` from a settled `running`, `handing-off` from either,
 *  and `handed-off` from a plain `stopped`. Silent for `running` and
 *  `stopped` themselves: those two read correctly from the action slot alone
 *  and gain nothing from a second label saying the same thing.
 *
 *  A kill in flight is the one thing that shows over `running` as well. The
 *  action slot cannot say it — the slider is the same slider before and after
 *  the pull — and the list row has said `Stopping…` since it could, so
 *  without this the two screens disagree for as long as the kill takes.
 *  `statePill` reads the flag rather than the word, so what is drawn over a
 *  `running` resident being killed is the same pill the row draws. */
export function refreshStatePill(shell: HTMLElement, state: SessionState): void {
  const slot = shell.querySelector('.state-slot') as HTMLElement;
  slot.replaceChildren();
  if (state.stopping === true
    || (state.stateWord !== 'running' && state.stateWord !== 'stopped')) {
    slot.appendChild(statePill(state.stateWord, state.stopping));
  }
}

/** The folder and, once known, the model — named once in the header rather
 *  than repeated in the conversation on every turn. The model is absent until
 *  the harness has answered a first message, so the line reads as folder-only
 *  until then rather than waiting to appear at all. */
export function refreshSessionContext(shell: HTMLElement, state: SessionState): void {
  const ctx = shell.querySelector('[data-session-context]') as HTMLElement;
  const parts: string[] = [];
  if (state.dir) parts.push(shortDir(state.dir));
  // A session on Ollama says so beside its model, in the badge's words, since
  // the model name alone does not say who is serving it.
  if (state.provider !== undefined) parts.push(harnessBadgeText(state.harness ?? 'codex', state.provider));
  // `claude-opus-5 → sonnet` while a switch is outstanding, and that arrow is
  // the whole of the pending state — no spinner and no banner, because the
  // switch takes effect on the *next* turn and there is nothing in flight to
  // watch. It clears when the harness names something other than what it was
  // running at the moment of the tap; see `pendingHarnessModel`.
  //
  // The left-hand side is dropped where nothing has been reported, rather than
  // written as an empty string or filled in from the tap: `→ sonnet` says a
  // switch was asked for, while `sonnet` alone would claim the resident is
  // already running it.
  if (state.switchingTo) {
    parts.push(state.harnessModel ? `${state.harnessModel} → ${state.switchingTo}` : `→ ${state.switchingTo}`);
  } else if (state.harnessModel) {
    parts.push(state.harnessModel);
  }
  ctx.textContent = parts.join(' · ');
  // The pending target on its own attribute as well as in the text: the line
  // is one string with a folder in it, and a test that had to parse it back
  // out would be asserting on the separator rather than on the state.
  if (state.switchingTo) ctx.setAttribute('data-harness-model-pending', state.switchingTo);
  else ctx.removeAttribute('data-harness-model-pending');
  // The whole path, for anywhere a pointer exists. Not the phone — nothing
  // there can reveal it — so it is the shortened line that has to say enough
  // on its own, and this is only for a desktop browser looking at the same app.
  if (state.dir) ctx.setAttribute('title', state.dir);
}

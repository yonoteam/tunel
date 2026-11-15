import { basename, el, residentDisplayName } from './parts.js';
import type { Handlers } from './types.js';
import {
  stopStatusText, stopBannerClass, resumeStatusText, resumeBannerClass, resumeBannerIcon, stopBannerIcon,
  stoppedDivider,
} from './session-status.js';
import { refreshTail, isThinkingNow } from './session-tail.js';
import { DEFAULT_DISPLAY_PREFS } from '../store.js';
import { MEDIA_SETTLED_EVENT } from '../audio-capture.js';
import {
  composer, refreshSendState, restoreUndeliveredDraft, refreshStopSlot, refreshResumeSlot, refreshActionSlot,
  applyMode, refreshStatePill, refreshSessionContext, fitComposer,
} from './session-shell.js';
import { pathIcon } from './session-parts.js';
import { FOLDER_STROKE, FOLDER_VIEWBOX, contextGauge, folderBoxPx } from './gauge.js';
import { renderCompactSheet } from './compact-sheet.js';
import { renderModelSheet } from './model-sheet.js';
import { forgetDismissible, renderForgetConfirmation, renderForgetStatus } from './list.js';
import {
  captureBulkSelectionFocus, renderBulkRemovalControls, renderBulkSelectionControl,
} from './bulk-removal.js';
import { STATUS_PHRASE, statusDot, statusLabel, spawnedName } from './status-dot.js';
import type { SessionState } from './session-parts.js';
import { byRecency, unidentifiedChildId } from '../model/workspaces.js';
import { FOUND_HINT, FOUND_LABEL } from '../model/found-words.js';
import type { ActivityRow } from '../model/types.js';
// Re-exported so the status vocabulary's callers can keep importing it from
// here — the split is an internal one, not a change to this module's surface.
export { isDefiniteResumeRefusal } from './session-status.js';
export { stopStatusText, stopBannerClass, resumeStatusText, resumeBannerClass, resumeBannerIcon, stopBannerIcon, stoppedDivider };
// Re-exported for the same reason: the shared constants, the row builders and
// the icon helpers live in `session-parts.ts`, but callers — including this
// module's own tests — already reach them through here.
export { COMPOSER_MAX_ROWS, GAP_PAGE, traceRow, chatFailureRow, pathIcon, crossIcon, sendIcon } from './session-parts.js';
export type { SessionState, SessionMode, TraceContext } from './session-parts.js';

/** The thinking gears, refreshed on every render and outside the tail's
 *  redraw plan: whether they show depends on the newest record and the state
 *  word, and a tail that skipped its redraw has still been asked. The strip
 *  they sit in is kept free at the end of the conversation only while the
 *  switch is on, so the conversation never moves as they come and go. */
function refreshThinking(shell: HTMLElement, modelId: string, state: SessionState): void {
  const on = (state.display ?? DEFAULT_DISPLAY_PREFS).thinkingAnimation;
  shell.toggleAttribute('data-thinking-strip', on);
  const gears = shell.querySelector('.composer [data-thinking]') as HTMLElement | null;
  if (gears) gears.hidden = !(on && isThinkingNow(modelId, state));
}

/** The app hands the header a normalized eligibility decision and the same
 *  list/removal projection used elsewhere. Preserve the action and sheet nodes
 *  across unrelated trace rerenders so an open confirmation does not lose
 *  focus while another record arrives. */
function refreshSessionRemoval(
  shell: HTMLElement, modelId: string, state: SessionState, h: Handlers,
): void {
  const top = shell.querySelector('[data-session-top]') as HTMLElement | null;
  const slot = shell.querySelector('[data-session-remove-slot]') as HTMLElement | null;
  if (!top || !slot) return;

  const row = state.row?.id === modelId ? state.row : null;
  const eligible = state.canRemove === true && row !== null && state.removal !== undefined;
  let action = top.querySelector('[data-session-remove]') as HTMLButtonElement | null;
  if (eligible && row) {
    if (!action) {
      action = el('button', { className: 'btn btn--sm session-remove-action' }, 'Remove') as HTMLButtonElement;
      action.setAttribute('data-session-remove', modelId);
      action.addEventListener('click', () => h.onConfirmForget(modelId));
      top.appendChild(action);
    }
    const name = residentDisplayName(row);
    action.setAttribute('aria-label', `Remove ${name}`);
    action.title = `Remove ${name}`;
    action.style.cssText = 'display:inline-flex;align-items:center;justify-content:center;'
      + 'flex:none;min-width:44px;min-height:44px;padding:0 10px;';
  } else {
    action?.remove();
  }

  const removal = state.removal;
  const confirming = eligible && removal?.confirming === modelId;
  if (!confirming || !row || !removal) {
    const forget = removal?.forget?.modelId === modelId ? removal.forget : undefined;
    if (!forget) {
      slot.replaceChildren();
      return;
    }
    const key = JSON.stringify([
      'outcome', modelId, row?.dir ?? state.dir ?? null,
      forget.state, forget.result ?? null, forget.repeat ?? null,
    ]);
    const existing = slot.firstElementChild as HTMLElement | null;
    if (existing?.getAttribute('data-removal-key') === key) return;
    const feedback = renderForgetStatus(forget,
      residentDisplayName(row ?? { id: modelId, dir: state.dir }));
    feedback.setAttribute('data-session-forget', '');
    feedback.setAttribute('data-removal-key', key);
    const shown = forgetDismissible(forget, feedback);
    if (shown) slot.replaceChildren(shown);
    else slot.replaceChildren();
    return;
  }

  const forget = removal.forget?.modelId === modelId ? removal.forget : undefined;
  const key = JSON.stringify([
    modelId, row.dir ?? null,
    forget?.state ?? null, forget?.result ?? null, forget?.repeat ?? null,
    removal.finishedRemovalCount ?? null,
  ]);
  const existing = slot.firstElementChild as HTMLElement | null;
  if (existing?.getAttribute('data-removal-key') === key) return;

  const confirmation = renderForgetConfirmation(row, h, forget, removal.finishedRemovalCount ?? 0);
  confirmation.setAttribute('data-session-remove-confirmation', '');
  confirmation.setAttribute('data-removal-key', key);
  slot.replaceChildren(confirmation);
}

/** How much of the screen has to disappear before we call it "something is
 *  covering the bottom", rather than the viewport merely moving.
 *
 *  Below any keyboard on any phone, and above the largest browser-chrome
 *  change (a URL bar is well under half of this). The smallest iPhone
 *  keyboard is around 216pt.
 *
 *  A pinch is excluded by arithmetic, not by this threshold: it shrinks
 *  `visualViewport.height` as much as any keyboard (height is reported in
 *  CSS pixels divided by scale — half the screen at scale 2), while covering
 *  nothing. The comparison below multiplies the scale back out, so a pinched
 *  reader keeps the home-indicator clearance the keys have not taken. */
const KEYBOARD_MIN_PX = 150;

/** Releases the viewport listeners belonging to the shell currently mounted in
 *  a root, keyed by the root so two roots — the app has one, the unit tests
 *  make several — cannot detach each other's. Weak, so a root that goes out of
 *  scope takes its entry with it. */
const columnLock = new WeakMap<HTMLElement, () => void>();

/** How many animation frames after a nudge the column's lock is applied
 *  again. See `lockColumnToVisualViewport`. */
export const RELOCK_FRAMES = 4;

const DOCUMENT_NUDGES = ['focusin', 'focusout', 'visibilitychange'] as const;
const WINDOW_NUDGES = ['pageshow', 'scroll', MEDIA_SETTLED_EVENT] as const;

/** Keeps the session column exactly on the part of the screen the reader can
 *  see: height from `visualViewport.height`, position from
 *  `visualViewport.offsetTop`. The trace pane needs no sizing of its own —
 *  it is the column's one `flex:1` child (`.session-column` in app.css), so
 *  the engine gives it what is left after the bar, the slots, the composer
 *  and the sliders, at every layout. Two attempts computed that remainder in
 *  script — one took a share of the viewport, one measured the column — and
 *  both were wrong on a phone in ways every gate missed.
 *
 *  Why the column is `position:fixed` *and* translated: on iOS the keyboard
 *  shrinks only the visual viewport — `vh` and the layout viewport never move
 *  — and the browser then scrolls to reveal the focused composer, deciding
 *  that scroll from the geometry at focus time. An in-flow column is carried
 *  off the top of the phone by that scroll (the operator's report, verbatim:
 *  "everything goes beyond the top of the screen"), and shrinking the pane
 *  afterwards only opens dead space above the keyboard. A fixed element does
 *  not ride the document scroll, but it is anchored to the *layout* viewport,
 *  so a visual-viewport pan still slides it off screen; the translateY is
 *  what makes it follow the pan. `scroll` on `visualViewport` is therefore
 *  load bearing here, not a nicety — the pan fires no `resize` when the
 *  height does not change (a pinch does the same). The window's own `resize`
 *  is kept for a layout change that fires nothing else.
 *
 *  A reader at the newest records stays at them across a height change: the
 *  pane shrinking under the keyboard would otherwise leave `scrollTop` where
 *  it was and hide the newest lines behind the composer — the pin mirrors
 *  what `refreshTail` does when a record arrives.
 *
 *  Only writes when the pair actually changes. A pinch produces a stream of
 *  `scroll` events, and a style write per event would relayout a scroller
 *  mid-gesture; measured on the previous sizer, a redundant write cost a
 *  keyboard scroll ~300ms of not starting. Values are not rounded for the
 *  same reason — any difference from what the engine already resolved is a
 *  relayout. */
function lockColumnToVisualViewport(column: HTMLElement): () => void {
  const vv = window.visualViewport;
  if (!vv) return () => {};

  let wrote = '';
  let frame = 0;
  let framesLeft = 0;
  const release = (): void => {
    vv.removeEventListener('resize', apply);
    vv.removeEventListener('scroll', apply);
    window.removeEventListener('resize', apply);
    for (const type of DOCUMENT_NUDGES) document.removeEventListener(type, kick);
    for (const type of WINDOW_NUDGES) window.removeEventListener(type, kick);
    if (frame !== 0) cancelAnimationFrame(frame);
    frame = 0;
  };
  // Events that do not report the viewport but follow moments it may have
  // changed with nothing telling the page. The microphone permission sheet is
  // the case behind this: it dismisses the keyboard and no `visualViewport`
  // event arrives, so the column stayed at keyboard height, translated down by
  // where the keyboard had panned it, until something read the viewport
  // again — and one read put it back. (Reproduced in WebKit at iPhone metrics
  // by removing the keyboard's numbers with no event; that the iOS sheet does
  // exactly this is inferred from the phone's symptom.) Each of these reads it now, and reads it
  // again over the next `RELOCK_FRAMES` frames, because the numbers may land
  // a frame or two after the event. `apply` writes nothing when they have not
  // moved, so a nudge that finds nothing changed costs a read.
  function kick(): void {
    if (window.scrollY !== 0) window.scrollTo(0, 0);
    apply();
    // `apply` releases everything when the column has gone.
    if (!column.isConnected) return;
    framesLeft = RELOCK_FRAMES;
    if (frame === 0 && framesLeft > 0) frame = requestAnimationFrame(again);
  }
  function again(): void {
    frame = 0;
    apply();
    framesLeft -= 1;
    if (framesLeft > 0 && column.isConnected) frame = requestAnimationFrame(again);
  }
  function apply(): void {
    // The shell this column is can be torn out from under us by any other
    // screen's render, which has no reason to know this listener exists.
    // Self-releasing here rather than asking every caller to remember costs a
    // detached subtree held until the next viewport event at worst.
    if (!column.isConnected) { release(); return; }
    const h = vv!.height;
    const y = vv!.offsetTop;
    const key = `${h}:${y}`;
    if (h <= 0 || key === wrote) return;
    wrote = key;
    const tail = column.querySelector<HTMLElement>('.trace-tail');
    // Read before the writes below relayout the pane; same 8px tolerance as
    // `refreshTail`'s own pin.
    const atBottom = tail !== null && tail.scrollHeight - tail.scrollTop - tail.clientHeight < 8;
    column.style.height = `${h}px`;
    column.style.transform = y === 0 ? '' : `translateY(${y}px)`;
    // Says whether something is covering the bottom of the screen, so the CSS
    // can stop reserving room for a home indicator that is behind it.
    //
    // `env(safe-area-inset-bottom)` is a constant: it describes the phone, not
    // the moment, so it keeps reserving 34px under the stop slider while the
    // keyboard is sitting on that exact area. With the column now pinned to
    // the visible region, that reservation became a visible grey band between
    // the sliders and the keys — reported from a phone as "there is grey space
    // between the sliders and the keyboard", about three quarters of the stop
    // slider's height, which is the 34px inset plus the slot's own 12px.
    //
    // Threshold, not a boolean: iOS moves the visual viewport for things that
    // are not the keyboard, and a URL bar collapsing makes it *taller*. Only a
    // large loss means something is occupying the bottom of the screen, and no
    // keyboard is anywhere near this small. The scale factor is what tells a
    // keyboard from a pinch — see the comment on KEYBOARD_MIN_PX. The layout
    // reference is `documentElement.clientHeight` and deliberately not
    // `window.innerHeight`: on iOS the latter follows the visual viewport
    // under zoom (and in some versions the keyboard), which would make this
    // difference read zero exactly when the keys are up.
    const covered = document.documentElement.clientHeight - h * (vv!.scale || 1) > KEYBOARD_MIN_PX;
    column.toggleAttribute('data-bottom-covered', covered);
    if (tail && atBottom) tail.scrollTop = tail.scrollHeight;
  }
  vv.addEventListener('resize', apply, { passive: true });
  vv.addEventListener('scroll', apply, { passive: true });
  window.addEventListener('resize', apply, { passive: true });
  for (const type of DOCUMENT_NUDGES) document.addEventListener(type, kick, { passive: true });
  for (const type of WINDOW_NUDGES) window.addEventListener(type, kick, { passive: true });
  apply();
  return release;
}

/** The same glyph the browse screen draws for a directory. Duplicated as a
 *  path rather than shared, because a folder that looks slightly different in
 *  the header from the one in the listing reads as a different thing; the two
 *  must stay identical if either is ever redrawn. */
const FOLDER_D = 'M3 7.5A1.5 1.5 0 014.5 6h4.2l2 2.4h8.8A1.5 1.5 0 0121 9.9V18a1.5 1.5 0 01-1.5 1.5h-15A1.5 1.5 0 013 18z';

/** The way into this session's files, in the top-right corner of its header.
 *  The explorer it opens is rooted at the resident's own working directory,
 *  which is why the button belongs to a conversation rather than to the launch
 *  picker: the question "what is in here" is asked about one resident, and the
 *  answer differs between them.
 *
 *  `null` where the caller has wired no handler — see `onOpenFiles` in
 *  `types.ts`. Nothing else on this bar is conditional, so the absence is the
 *  one thing to know when a build shows no way in.
 *
 *  A real `<button>`: `assertTargets` (`parts.ts`) selects native controls and
 *  `[role=button]`/`[data-tap]` and measures nothing else, so anything else
 *  here would be a control the 44px rule never sees. 44 square with a 20px
 *  glyph in it, exactly as the session list's bell is — the target is the
 *  square, not the icon's own box (`svg.i` is 1em). Set inline rather than in
 *  `app.css` because the geometry has to hold whether or not the stylesheet is
 *  the one this build ships with; the CSP allows it (`style-src
 *  'unsafe-inline'`).
 *
 *  `margin-left:auto` is what puts it in the corner, and it is also what keeps
 *  the bar intact on a narrow screen: the free space collapses into that
 *  margin first, and only then does the `h2` — which is `min-width:0` and
 *  ellipsised — give way. The button itself never shrinks (`flex:none`), so a
 *  long session id cannot squeeze the target below 44px or push it off the
 *  edge. */
function filesButton(modelId: string, h: Handlers): HTMLElement | null {
  if (!h.onOpenFiles) return null;
  const btn = el('button', { className: 'files-btn' });
  // Carries the session it belongs to, so what the button opens is readable
  // from the DOM rather than only from the closure below.
  btn.setAttribute('data-open-files', modelId);
  // The glyph says "folder" to a reader who can see it and nothing at all to
  // one who cannot, so the control is named for both.
  btn.setAttribute('aria-label', 'Files');
  btn.title = 'Files';
  btn.style.cssText = 'display:inline-flex;align-items:center;justify-content:center;'
    + 'flex:none;width:44px;height:44px;border-radius:11px;'
    + 'margin-right:6px;color:var(--accent);';
  // Sized so the folder's own closed outline stands 95% as tall as the gauge's
  // ring beside it — the operator asked for the two glyphs to read as one
  // family, and a 20px glyph drew an 11px folder against a 31px ring because
  // this path's ink occupies only 13.5 of its 24-unit box vertically. The box
  // is cropped to the ink and sized from the ring; see `gauge.ts`.
  //
  // `margin-left:auto` moved to the gauge, which is now the first of the two.
  const { width, height } = folderBoxPx();
  const glyph = pathIcon([FOLDER_D]);
  glyph.setAttribute('viewBox', FOLDER_VIEWBOX);
  glyph.setAttribute('width', width.toFixed(2));
  glyph.setAttribute('height', height.toFixed(2));
  glyph.setAttribute('stroke-width', String(FOLDER_STROKE));
  glyph.setAttribute('data-folder-ink', '');
  glyph.style.width = `${width.toFixed(2)}px`;
  glyph.style.height = `${height.toFixed(2)}px`;
  btn.appendChild(glyph);
  btn.addEventListener('click', () => h.onOpenFiles!(modelId));
  return btn;
}

function refreshFilesButton(shell: HTMLElement, modelId: string, state: SessionState, h: Handlers): void {
  const actions = shell.querySelector('[data-session-trailing-actions]') as HTMLElement | null;
  if (!actions) return;
  const existing = actions.querySelector('[data-open-files]');
  const allowed = h.onOpenFiles !== undefined
    && (state.native === undefined || state.native.controls.fileRoot);
  if (!allowed) { existing?.remove(); return; }
  if (!existing) {
    const button = filesButton(modelId, h);
    if (button) actions.appendChild(button);
  }
}

/** The chevron that says the title opens something. Down, and never flipped
 *  when the sheet is open: what it opens is a sheet at the *bottom* of the
 *  screen, so a chevron that turned to point up would be pointing away from
 *  the thing it just revealed. */
const CHEVRON_D = 'M6 9.5l6 6 6-6';

/** The session's name, and — where a caller has wired the picker — the control
 *  that opens the model sheet.
 *
 *  **The `<button>` is nested inside the `<h2>`; the tag is not replaced.** An
 *  `h2` inside a `button` is invalid HTML, and swapping one for the other loses
 *  three things at once: `.session-top h2` in `app.css` stops matching, taking
 *  the ellipsis and the shrink with it; the UA's own button chrome appears; and
 *  the heading leaves the accessibility tree, so nothing on this screen is a
 *  heading any more.
 *
 *  Three pieces of geometry are load-bearing and each is set where it has to
 *  hold. The **44px box** is inline, exactly as the files button's is, because
 *  the title is now a control and `assertTargets` measures every control's
 *  height — a bar sized to a 16px heading gives it 22. The **chevron is
 *  `flex:none`**, so a long folder name is eaten out of the text and never out
 *  of the glyph that says the title does something. And the **ellipsis chain**
 *  is in `app.css` (`.session-top h2 .title-btn`), because it is three
 *  properties on two elements that only mean anything together.
 *
 *  `null` handler draws the heading it has always been rather than a control
 *  that does nothing — `onOpenFiles`'s rule, and for its reason: a build that
 *  has not wired this has no way in, which is visible in one glance rather
 *  than on the second tap. */
function addModelPickerButton(heading: HTMLElement, modelId: string, label: HTMLElement, h: Handlers): void {
  const btn = el('button', { className: 'title-btn' }) as HTMLButtonElement;
  btn.setAttribute('data-model-picker', modelId);
  // What it opens is a modal sheet, and the glyph says "there is more here" to
  // a reader who can see it and nothing at all to one who cannot.
  btn.setAttribute('aria-haspopup', 'dialog');
  btn.setAttribute('aria-label', 'Model');
  btn.style.cssText = 'display:inline-flex;align-items:center;gap:4px;'
    + 'min-width:0;max-width:100%;min-height:44px;';
  const chev = pathIcon([CHEVRON_D]);
  chev.setAttribute('data-title-chevron', '');
  (chev as unknown as HTMLElement).style.flex = 'none';
  btn.append(label, chev);
  btn.addEventListener('click', () => h.onOpenModelPicker?.(modelId));
  heading.appendChild(btn);
}

function canSelectNativeModel(state: SessionState): boolean {
  return state.native === undefined || state.native.controls.modelSelection;
}

function sessionTitle(modelId: string, state: SessionState, h: Handlers): HTMLElement {
  const heading = el('h2');
  // The text is its own element either way, so the refresh below patches one
  // node whether or not this is a control: the folder name arrives with the
  // activity row, which is after the shell is built.
  const label = el('span', { className: 'title-text' });
  label.setAttribute('data-session-title', '');
  if (!h.onOpenModelPicker || !canSelectNativeModel(state)) {
    heading.appendChild(label);
    return heading;
  }
  addModelPickerButton(heading, modelId, label, h);
  return heading;
}

/** The name in the bar, patched rather than rebuilt.
 *
 *  It is `basename(dir, id)` — the folder, falling back to the id where a
 *  resident has no directory — which is the same rule the session's own row on
 *  the list reads, so the screen is named the way the row that opened it was.
 *  The directory arrives with the activity map, which is after this shell was
 *  built, so the text cannot simply be written once at creation.
 *
 *  Patched because the control around it is under the operator's thumb: the
 *  activity map lands on a timer they did not choose, and rebuilding a button
 *  mid-tap is how a control stops responding to the finger already on it. */
function refreshSessionTitle(shell: HTMLElement, modelId: string, state: SessionState, h: Handlers): void {
  const label = shell.querySelector('[data-session-title]') as HTMLElement | null;
  if (!label) return;
  const text = state.title ?? basename(state.dir, modelId);
  if (label.textContent !== text) label.textContent = text;
  const heading = label.closest('h2');
  if (!heading) return;
  const button = heading.querySelector('[data-model-picker]');
  const allowed = h.onOpenModelPicker !== undefined && canSelectNativeModel(state);
  if (allowed && !button) {
    label.remove();
    addModelPickerButton(heading, modelId, label, h);
  } else if (!allowed && button) {
    button.replaceWith(label);
  }
}

/** The gauge in the header, rebuilt whenever its number moves.
 *
 *  Rebuilt rather than patched: it is one small `<button>` with nothing inside
 *  it a person can be in the middle of — no text field, no open disclosure, no
 *  focus worth preserving — so the reuse-by-identity discipline the composer
 *  and the enrolment control need does not buy anything here. The slot itself
 *  is built once with the shell, so an incoming frame cannot take the control
 *  away with it. */
function refreshContextGauge(
  shell: HTMLElement, modelId: string, state: SessionState, h: Handlers,
): void {
  const slot = shell.querySelector('[data-context-slot]') as HTMLElement | null;
  if (!slot) return;
  if (!h.onOpenContext || (state.native !== undefined && !state.native.controls.contextUsage)) {
    slot.replaceChildren();
    return;
  }
  slot.replaceChildren(contextGauge(
    modelId, state.row, h.onOpenContext, state.native?.controls.compaction ?? true,
  ));
}

function refreshNativeReadOnly(shell: HTMLElement, modelId: string, state: SessionState, h: Handlers): void {
  const slot = shell.querySelector('[data-native-read-only-slot]') as HTMLElement | null;
  if (!slot) return;
  const readOnly = state.native !== undefined && !state.native.controls.directInput;
  if (!readOnly) { slot.replaceChildren(); return; }
  const line = el('div', { className: 'native-read-only' },
    'No measured direct-input route. This native conversation is read-only.');
  line.setAttribute('data-native-read-only', '');
  // Neither harness takes a message for a sub-agent directly (measured); its
  // parent can relay one, in the parent's own conversation. Patched in place,
  // never rebuilt: it sits where a thumb rests.
  const relay = state.native?.owner && state.row && h.onAskParentRelay ? state.native.owner : null;
  const existing = slot.querySelector<HTMLButtonElement>('[data-ask-parent-relay]');
  if (!relay) { slot.replaceChildren(line); return; }
  const button = existing ?? (el('button', { className: 'btn btn--wide' }) as HTMLButtonElement);
  button.setAttribute('data-ask-parent-relay', '');
  button.textContent = 'Ask the parent to relay';
  button.setAttribute('aria-label', `Ask ${relay.name} to relay a message`);
  button.style.minHeight = '44px';
  button.onclick = () => h.onAskParentRelay?.(relay.id, modelId);
  slot.replaceChildren(line, button);
}

function refreshNativeScopeCopy(shell: HTMLElement, state: SessionState): void {
  const slot = shell.querySelector('[data-native-scope-copy]') as HTMLElement | null;
  if (!slot) return;
  const isOwnerUnitFiles = state.native?.executionScope === 'owner-unit'
    && state.native.controls.fileRoot;
  slot.textContent = isOwnerUnitFiles ? 'The files root belongs to the owning execution unit.' : '';
  slot.hidden = !isOwnerUnitFiles;
}

function refreshPaneSwitch(shell: HTMLElement, modelId: string, state: SessionState, h: Handlers): void {
  const slot = shell.querySelector('[data-session-pane-switch]') as HTMLElement;
  slot.replaceChildren();
  if (!state.spawnedPaneAvailable || !h.onOpenSpawnedPane || !h.onShowConversationPane) {
    slot.hidden = true;
    return;
  }
  slot.hidden = false;
  slot.setAttribute('role', 'tablist');
  slot.setAttribute('aria-label', 'Resident views');
  for (const [pane, label] of [
    ['conversation', 'Conversation'], ['spawned', 'Spawned'],
  ] as const) {
    const button = el('button', { className: 'session-pane-tab' }, label) as HTMLButtonElement;
    button.setAttribute('data-session-pane', pane);
    button.setAttribute('role', 'tab');
    button.setAttribute('aria-selected', String((state.pane ?? 'conversation') === pane));
    button.setAttribute('aria-pressed', String((state.pane ?? 'conversation') === pane));
    button.style.minHeight = '44px';
    button.addEventListener('click', () => pane === 'spawned'
      ? h.onOpenSpawnedPane!(modelId) : h.onShowConversationPane!(modelId));
    slot.appendChild(button);
  }
}

function refreshSpawnedEditAction(
  shell: HTMLElement, modelId: string, state: SessionState, h: Handlers,
): void {
  let button = shell.querySelector('[data-spawned-edit]') as HTMLButtonElement | null;
  const inSpawnedPane = (state.pane ?? 'conversation') === 'spawned';
  const active = state.bulkRemoval?.active === true
    && state.bulkRemoval.scope?.kind === 'children'
    && state.bulkRemoval.scope.parentId === modelId;
  const confirming = active && state.bulkRemoval?.confirming === true;
  const visible = inSpawnedPane && state.spawnedPaneAvailable && !confirming;
  if (!visible) {
    button?.remove();
    return;
  }
  if (!button) {
    const actions = shell.querySelector('[data-session-trailing-actions]') as HTMLElement | null;
    if (!actions) return;
    button = el('button', { className: 'spawned-edit-button' }, 'Edit') as HTMLButtonElement;
    button.type = 'button';
    button.setAttribute('data-spawned-edit', '');
    button.style.cssText = 'flex:none;min-width:44px;height:44px;padding:0 5px;';
    const files = actions.querySelector('[data-open-files]');
    if (files) actions.insertBefore(button, files);
    else actions.appendChild(button);
  }
  button.setAttribute('data-edit-residents', '');
  if (active) {
    button.textContent = 'Done';
    button.setAttribute('data-bulk-done', '');
    button.setAttribute('aria-label', 'Done editing spawned residents');
    button.onclick = () => h.onBulkExit?.();
  } else {
    button.removeAttribute('data-bulk-done');
    button.textContent = 'Edit';
    button.setAttribute('aria-label', 'Edit spawned residents');
    button.onclick = () => h.onBulkEdit?.({ kind: 'children', parentId: modelId });
  }
  button.disabled = h.onBulkEdit === undefined && !active;
}

function refreshSpawnedPane(
  shell: HTMLElement, modelId: string, state: SessionState, h: Handlers,
): void {
  const pane = shell.querySelector('[data-spawned-pane]') as HTMLElement;
  const restoreBulkFocus = captureBulkSelectionFocus(pane);
  pane.replaceChildren();
  const inSpawnedPane = (state.pane ?? 'conversation') === 'spawned';
  pane.hidden = !inSpawnedPane;
  if (!inSpawnedPane) return;

  const spawned = state.spawnedPane;
  const gap = spawned?.gap;
  if (gap && gap.count > 0) {
    const marker = el('div', { className: 'gapmark native-gap' });
    marker.setAttribute('data-native-gap', '');
    marker.appendChild(el('span', { className: 'rule' }));
    const load = el('button', {}, `Show ${gap.count} earlier`) as HTMLButtonElement;
    load.setAttribute('data-expand-native-gap', '');
    load.style.minHeight = '44px';
    load.addEventListener('click', () => h.onExpandGap(`native-unattributed/${modelId}`));
    marker.appendChild(load);
    marker.appendChild(el('span', { className: 'rule' }));
    pane.appendChild(marker);
  }

  const children = el('section', { className: 'spawned-child-section' });
  children.setAttribute('aria-label', 'Immediate spawned sub-agents');
  const heading = el('div', { className: 'spawned-child-heading' });
  heading.appendChild(el('h3', {}, 'Spawned'));
  const allRows = state.allModels ?? spawned?.children ?? [];
  const finished = spawned?.finished;
  const displayedChildren = [...(spawned?.children ?? []), ...(finished?.rows ?? [])];
  const scope = { kind: 'children' as const, parentId: modelId };
  const bulkControls = renderBulkRemovalControls(
    scope, displayedChildren, allRows, state.bulkRemoval, h, state.bulkConnected ?? true,
  );
  bulkControls.setAttribute('data-spawned-bulk', modelId);
  // Edit/Done lives in the stable header action cluster; keeping another copy
  // in this pane would add a row and split the same action across two places.
  bulkControls.querySelector('[data-edit-residents]')?.remove();
  bulkControls.querySelector('[data-bulk-done]')?.remove();
  heading.appendChild(bulkControls);
  children.appendChild(heading);
  const selecting = state.bulkRemoval?.active === true
    && state.bulkRemoval.scope?.kind === 'children'
    && state.bulkRemoval.scope.parentId === modelId ? state.bulkRemoval : undefined;
  if (!spawned || (displayedChildren.length === 0 && !spawned.unidentified
    && (finished?.total ?? 0) === 0)) {
    children.appendChild(el('p', { className: 'hint' }, 'No spawned residents.'));
  } else {
    const list = el('div', { className: 'spawned-child-list' });
    // Newest activity first, by the row's own measured `last_activity`: the
    // child the operator just caused to exist is the one at the top. The
    // operator's words were "ordered by recency because to identify them
    // quickly", and neither the arrival order nor the names say which is which.
    for (const child of byRecency(spawned.children)) {
      if (child.origin === 'found') {
        list.appendChild(foundRow(modelId, child, selecting !== undefined, h));
        continue;
      }
      list.appendChild(spawnedResidentRow(modelId, child, scope, allRows, selecting, h));
    }
    if (spawned.unidentified) list.appendChild(unidentifiedRow(modelId, selecting !== undefined, h));
    for (const child of finished?.rows ?? []) {
      list.appendChild(spawnedResidentRow(modelId, child, scope, allRows, selecting, h));
    }
    if ((finished?.total ?? 0) > 0 && finished) {
      list.appendChild(finishedChildrenRow(modelId, finished, h));
    }
    children.appendChild(list);
  }
  pane.appendChild(children);
  restoreBulkFocus();
}

function spawnedResidentRow(
  modelId: string, child: ActivityRow, scope: { kind: 'children'; parentId: string },
  allRows: readonly ActivityRow[], selecting: NonNullable<SessionState['bulkRemoval']> | undefined,
  h: Handlers,
): HTMLElement {
  const item = el('article', { className: 'spawned-child' });
  item.setAttribute('data-spawned-child', child.id);
  item.setAttribute('aria-label', statusLabel(child));
  item.appendChild(statusDot(child));
  const open = el('button', { className: 'btn btn--wide spawned-child-open' }) as HTMLButtonElement;
  if (child.execution_kind === 'native' && child.native_task_label) {
    open.appendChild(el('span', { className: 'spawned-task-label' }, child.native_task_label));
    if (child.name !== child.native_task_label) {
      open.appendChild(el('span', { className: 'spawned-nickname' }, child.name));
    }
  } else open.textContent = child.name;
  open.setAttribute('data-open-spawned-child', child.id);
  open.setAttribute('aria-label', `Open ${spawnedName(child)}`);
  open.style.minHeight = '44px';
  if (selecting) open.disabled = true;
  open.addEventListener('click', () => h.onOpenSpawnedChild?.(modelId, child.id));
  item.appendChild(open);
  if (selecting) item.appendChild(renderBulkSelectionControl(child, scope, allRows, selecting, h));
  const kind = child.execution_kind === 'native' ? 'Native task' : 'Independent child';
  const nativeState = child.execution_kind === 'native' ? child.native_state : undefined;
  item.appendChild(el('p', { className: 'hint' }, `${kind} · ${nativeState ?? child.state}`));
  return item;
}

function finishedChildrenRow(
  modelId: string, finished: NonNullable<NonNullable<SessionState['spawnedPane']>['finished']>,
  h: Handlers,
): HTMLElement {
  const item = el('article', { className: 'spawned-child spawned-finished-summary' });
  item.setAttribute('data-finished-children', modelId);
  const dot = el('span', { className: 'status-dot' });
  dot.setAttribute('aria-hidden', 'true');
  dot.style.visibility = 'hidden';
  item.appendChild(dot);
  const title = finished.failed > 0
    ? `${finished.total} finished, ${finished.failed} failed`
    : `${finished.total} finished`;
  const open = el('button', { className: 'btn btn--wide spawned-child-open' }, title) as HTMLButtonElement;
  open.style.minHeight = '44px';
  const after = finished.next;
  open.disabled = h.onListFinishedChildren === undefined
    || (finished.phase === 'walking' && after === undefined);
  open.addEventListener('click', () => h.onListFinishedChildren?.(modelId, finished.topId, after));
  item.appendChild(open);
  const hint = finished.phase === 'idle' ? 'Tap to list them.'
    : after !== undefined ? `Showing ${finished.rows.length}. Tap for more.` : undefined;
  if (hint !== undefined) item.appendChild(el('p', { className: 'hint' }, hint));
  return item;
}

/** A Claude Code process the resident started with a shell command, found
 *  running inside it. Read-only and never a control: it opens a conversation
 *  and carries no selection box, since there is nothing tunel could remove.
 *  Its name is the folder it works in; absent on the wire it reads as the id,
 *  which says nothing a person can use, so no nickname is drawn then. */
function foundRow(modelId: string, child: ActivityRow, selecting: boolean, h: Handlers): HTMLElement {
  const item = el('article', { className: 'spawned-child spawned-found' });
  item.setAttribute('data-spawned-child', child.id);
  item.setAttribute('data-spawned-found', '');
  const named = child.name !== child.id ? child.name : undefined;
  item.setAttribute('aria-label', named !== undefined ? `${FOUND_LABEL}: ${named}` : FOUND_LABEL);
  item.appendChild(statusDot(child));
  const open = el('button', { className: 'btn btn--wide spawned-child-open' }) as HTMLButtonElement;
  open.appendChild(el('span', { className: 'spawned-task-label' }, FOUND_LABEL));
  if (named !== undefined) open.appendChild(el('span', { className: 'spawned-nickname' }, named));
  open.setAttribute('data-open-found', child.id);
  open.setAttribute('aria-label', named !== undefined ? `Open ${FOUND_LABEL} (${named})` : `Open ${FOUND_LABEL}`);
  open.style.minHeight = '44px';
  if (selecting) open.disabled = true;
  open.addEventListener('click', () => h.onOpenFoundProcess?.(modelId, child.id));
  item.appendChild(open);
  item.appendChild(el('p', { className: 'hint' }, FOUND_HINT));
  return item;
}

/** Records from this resident's harness that no sub-agent could be keyed for,
 *  as one ordinary row with a readable conversation and no controls. Drawn
 *  last: it has no activity of its own to sort by, and it is the row the
 *  operator should least often need. */
function unidentifiedRow(modelId: string, selecting: boolean, h: Handlers): HTMLElement {
  const item = el('article', { className: 'spawned-child spawned-unidentified' });
  const id = unidentifiedChildId(modelId);
  item.setAttribute('data-spawned-child', id);
  item.setAttribute('data-spawned-unidentified', '');
  item.setAttribute('aria-label', 'Unidentified sub-agent');
  // Grey, "status unknown": nothing says whether whatever wrote these is
  // still running.
  const dot = el('span', { className: 'status-dot is-unknown' });
  dot.setAttribute('data-status-dot', 'unknown');
  dot.appendChild(el('span', { className: 'vh' }, STATUS_PHRASE.unknown));
  item.appendChild(dot);
  const open = el('button', { className: 'btn btn--wide spawned-child-open' }, 'Unidentified sub-agent') as HTMLButtonElement;
  open.setAttribute('data-open-spawned-child', id);
  open.setAttribute('aria-label', 'Open Unidentified sub-agent');
  open.style.minHeight = '44px';
  if (selecting) open.disabled = true;
  open.addEventListener('click', () => h.onOpenSpawnedChild?.(modelId, id));
  item.appendChild(open);
  item.appendChild(el('p', { className: 'hint' }, 'Not matched to a sub-agent · read-only'));
  return item;
}


/** The Spawned pane is a different view, not an overlay below the parent's
 *  live controls. Keep every conversation slot mounted so a draft, focus, or
 *  pending control survives the switch, but make those stable nodes
 *  non-visible and non-interactive until Conversation is selected again. */
function refreshConversationRegions(shell: HTMLElement, inSpawnedPane: boolean): void {
  for (const selector of [
    '[data-context-slot]', '[data-session-remove]', '[data-session-remove-slot]',
    '[data-session-context]', '.state-slot', '.resume-slot',
    '.trace-tail', '[data-native-read-only-slot]', '.composer', '.action-slot', '.stop-slot',
  ]) {
    const node = shell.querySelector<HTMLElement>(selector);
    if (node) node.hidden = inSpawnedPane;
  }
  // This slot has its own capability-derived hidden state. Its normal refresh
  // runs before this pane refresh, so only hide it for Spawned; Conversation
  // leaves that truthful state untouched.
  if (inSpawnedPane) {
    const nativeScope = shell.querySelector<HTMLElement>('[data-native-scope-copy]');
    if (nativeScope) nativeScope.hidden = true;
  }
  const contextSlot = shell.querySelector<HTMLElement>('[data-context-slot]');
  if (contextSlot) contextSlot.style.display = inSpawnedPane ? 'none' : 'contents';
}

/** The sheet over the conversation, present only while it is open.
 *
 *  Appended to the shell rather than drawn into a slot, so it sits over
 *  everything the way the removal sheet sits over the session list. */
function refreshCompactSheet(
  shell: HTMLElement, modelId: string, state: SessionState, h: Handlers,
): void {
  const existing = shell.querySelector('[data-compact-wrap]');
  const contextAvailable = state.native === undefined || state.native.controls.contextUsage;
  const canCompact = (state.native === undefined || state.native.controls.compaction)
    && h.onCompact !== undefined;
  const open = state.compactOpen === true && h.onCloseCompact !== undefined
    && (contextAvailable || canCompact);
  if (!open) { existing?.remove(); return; }
  const sheet = renderCompactSheet(
    {
      modelId,
      ...(state.row !== undefined ? { row: state.row } : {}),
      ...(state.compact !== undefined ? { status: state.compact } : {}),
      canCompact,
    },
    { ...(canCompact ? { onCompact: h.onCompact! } : {}), onCloseCompact: h.onCloseCompact! },
  );
  if (existing) existing.replaceWith(sheet);
  else shell.appendChild(sheet);
}

/** The model sheet over the conversation, present only while it is open.
 *
 *  `refreshCompactSheet`'s shape and its reason: appended to the shell rather
 *  than drawn into a slot, so it sits over everything the way the removal sheet
 *  sits over the session list. Absent rather than hidden while it is shut —
 *  `assertTargets` skips a control inside a collapsed ancestor, so a sheet left
 *  in the tree with no height would take its buttons out of the only
 *  measurement that catches a mis-sized one. */
function refreshModelSheet(
  shell: HTMLElement, modelId: string, state: SessionState, h: Handlers,
): void {
  const existing = shell.querySelector('[data-model-sheet-wrap]');
  const open = state.modelPickerOpen === true && canSelectNativeModel(state)
    && h.onSetHarnessModel !== undefined
    && h.onCloseModelPicker !== undefined;
  if (!open) { existing?.remove(); return; }
  const sheet = renderModelSheet(
    {
      modelId,
      ...(state.row !== undefined ? { row: state.row } : {}),
      ...(state.harnessModel !== undefined ? { reported: state.harnessModel } : {}),
      ...(state.harnessModelSwitch !== undefined ? { status: state.harnessModelSwitch } : {}),
    },
    { onSetHarnessModel: h.onSetHarnessModel!, onCloseModelPicker: h.onCloseModelPicker! },
  );
  if (existing) existing.replaceWith(sheet);
  else shell.appendChild(sheet);
}

export function renderSession(
  root: HTMLElement, modelId: string, state: SessionState, h: Handlers,
  now: number = Date.now(),
): void {
  let shell = root.firstElementChild as HTMLElement | null;
  // Keyed on the model alone. The mode is an attribute *on* the shell, not
  // part of its identity, so a stop landing under the user switches what the
  // screen offers without taking the screen away — which is what two
  // differently-keyed shells did, one replaceChildren() at a time: the
  // composer went with them, and with it the half-typed message, the focus,
  // and on iOS the keyboard.
  const fresh = !shell || shell.getAttribute('data-session') !== modelId;
  if (fresh) {
    // The outgoing shell's viewport listeners outlive it otherwise, since
    // `visualViewport` holds them.
    columnLock.get(root)?.();
    columnLock.delete(root);
    root.replaceChildren();
    // `.session-column`: a fixed column locked to the visual viewport, whose
    // one flexible child is the trace tail — see the comment on
    // `lockColumnToVisualViewport` above for why the screen must not rely on
    // the document scrolling.
    shell = el('div', { className: 'session-column' });
    shell.setAttribute('data-session', modelId);
    // First in the shell, so it is reachable with a thumb at the top of the
    // screen — and the column never scrolls, so first means always on
    // screen. Built here with the rest of the shell rather than in a
    // refreshed slot, so an incoming frame cannot take the way out with it.
    const top = el('div', { className: 'session-top' });
    top.setAttribute('data-session-top', '');
    // Its label does not wrap: `.session-top .back-btn` in `app.css` pins it
    // with `flex:none`, so a long id squeezes the `h2` beside it and not the
    // way out. Three items share this bar and only one of them may give way.
    const back = el('button', { className: 'back-btn' }, '‹ Workspaces');
    back.setAttribute('data-back', '');
    back.addEventListener('click', () => h.onBack());
    top.appendChild(back);
    top.appendChild(sessionTitle(modelId, state, h));
    // The gauge leads the trailing pair, so the folder keeps the corner it has
    // always had and the new control does not displace a target the operator's
    // thumb already knows.
    const gauge = el('div', { className: 'ctx-slot' });
    gauge.setAttribute('data-context-slot', '');
    gauge.style.cssText = 'display:contents;';
    top.appendChild(gauge);
    const trailingActions = el('div', { className: 'session-trailing-actions' });
    trailingActions.setAttribute('data-session-trailing-actions', '');
    const files = filesButton(modelId, h);
    if (files) trailingActions.appendChild(files);
    top.appendChild(trailingActions);
    shell.appendChild(top);
    const paneSwitch = el('div', { className: 'session-pane-switch' });
    paneSwitch.setAttribute('data-session-pane-switch', '');
    shell.appendChild(paneSwitch);
    const removalSlot = el('div', { className: 'session-remove-slot' });
    removalSlot.setAttribute('data-session-remove-slot', '');
    shell.appendChild(removalSlot);
    // Where the harness's own per-turn init record used to land in the
    // conversation: named once, here, for as long as the session stays open —
    // not rebuilt on every frame, since refreshSessionContext only ever
    // updates this node's text.
    const context = el('div', { className: 'eyebrow session-context' });
    context.setAttribute('data-session-context', '');
    shell.appendChild(context);
    const nativeScopeCopy = el('div', { className: 'native-scope-copy' });
    nativeScopeCopy.setAttribute('data-native-scope-copy', '');
    shell.appendChild(nativeScopeCopy);
    shell.appendChild(el('div', { className: 'state-slot' }));
    shell.appendChild(el('div', { className: 'resume-slot' }));

    // The column's one flexible child (`.session-column > .trace-tail`,
    // app.css): it takes what is left of the visible viewport and scrolls
    // inside itself, so an unbounded stream can't push the controls
    // off-screen. The inline overflow (allowed by the CSP's style-src
    // 'unsafe-inline') keeps the tail a scroller even where the stylesheet
    // has not loaded — the unit tests' jsdom documents among them.
    const tail = el('div', { className: 'trace-tail trace' });
    tail.style.overflowY = 'auto';
    // A stable test hook for the device layer (`pwa/test/device/screen.ts`):
    // `.trace-tail` is also the class `session-shell.ts` toggles for the
    // settled dimming, which is not a selector a scroll/rebuild-count test
    // should have to share or become coupled to.
    tail.setAttribute('data-tail', '');
    shell.appendChild(tail);
    const spawnedPane = el('div', { className: 'spawned-pane' });
    spawnedPane.setAttribute('data-spawned-pane', '');
    spawnedPane.hidden = true;
    shell.appendChild(spawnedPane);

    // Both of the consequential controls sit below the box the message is
    // typed in: Send inside the composer under the field, Stop under that.
    // Nothing below reads this order — every slot is found by its class, and
    // `refreshActionSlot` and `refreshSendState` reach for `[data-pick-up]`
    // and `[data-chat]` by attribute — so the sequence here is a layout
    // decision and only that.
    //
    // The stop *status* trails the stop *control* rather than leading it: a
    // banner that appeared above the slider would push it down under the thumb
    // that had just let go of it.
    const nativeReadOnly = el('div', { className: 'native-read-only-slot' });
    nativeReadOnly.setAttribute('data-native-read-only-slot', '');
    shell.appendChild(nativeReadOnly);
    shell.appendChild(composer(shell, modelId, h, state.draft));
    shell.appendChild(el('div', { className: 'action-slot' }));
    shell.appendChild(el('div', { className: 'stop-slot' }));
    root.appendChild(shell);
    // A restored draft was written before the field could be measured.
    fitComposer(shell);
    // After the shell is in the document, not beside its creation: the lock
    // releases itself once its column is disconnected, and a column that has
    // not been appended yet is indistinguishable from one that has been
    // thrown away.
    columnLock.set(root, lockColumnToVisualViewport(shell));
  }
  const back = shell!.querySelector('[data-back]') as HTMLButtonElement | null;
  if (back) {
    back.textContent = state.backTarget === 'spawned' ? '‹ Spawned'
        : state.backTarget === 'conversation' ? '‹ Conversation' : '‹ Workspaces';
  }
  // Which pane this shell last drew, read before it is overwritten below. A
  // conversation coming back on screen — Spawned to Conversation, or a shell
  // first built with Spawned selected — is pinned to its newest records once
  // it is laid out again, because hiding the tail is where a real engine
  // forgets its scroll offset and the top is where it then reappears.
  // Operator, verbatim: "sometimes I was moved to the top of the
  // conversation, but I care more about the latest messages". An ordinary
  // refresh inside Conversation is not a return and keeps a reader's place
  // exactly as before.
  const pane = state.pane ?? 'conversation';
  const returningToConversation = pane === 'conversation' && shell!.getAttribute('data-pane') !== 'conversation';
  shell!.setAttribute('data-pane', pane);
  shell!.setAttribute('data-mode', state.mode);
  shell!.setAttribute('data-execution-kind', state.native ? 'native' : 'independent');
  if (state.native?.nativeGeneration !== undefined) {
    shell!.setAttribute('data-native-generation', String(state.native.nativeGeneration));
  } else {
    shell!.removeAttribute('data-native-generation');
  }
  refreshSessionTitle(shell!, modelId, state, h);
  refreshFilesButton(shell!, modelId, state, h);
  refreshPaneSwitch(shell!, modelId, state, h);
  refreshSpawnedEditAction(shell!, modelId, state, h);
  refreshSpawnedPane(shell!, modelId, state, h);
  refreshNativeReadOnly(shell!, modelId, state, h);
  refreshNativeScopeCopy(shell!, state);
  refreshSessionRemoval(shell!, modelId, state, h);
  refreshContextGauge(shell!, modelId, state, h);
  refreshCompactSheet(shell!, modelId, state, h);
  refreshModelSheet(shell!, modelId, state, h);
  refreshSessionContext(shell!, state);
  refreshStatePill(shell!, state);
  refreshStopSlot(shell!, state.stop);
  refreshResumeSlot(shell!, state);
  refreshActionSlot(shell!, modelId, state, h);
  if (pane === 'conversation') {
    const tail = shell!.querySelector('.trace-tail') as HTMLElement;
    // Laid out before it is measured: `refreshTail` reads the tail's own
    // geometry to decide whether the reader was at the bottom, and a hidden
    // element measures as nothing.
    tail.hidden = false;
    refreshTail(shell!, modelId, state, h, fresh, now);
  }
  refreshThinking(shell!, modelId, state);
  restoreUndeliveredDraft(shell!, state.chat);
  applyMode(shell!, state);
  // Last, and on every call: it reads both the field and whatever
  // refreshActionSlot just decided about a resume in flight. Read once at
  // creation too, by way of this same path — an empty field must show Send as
  // disabled from the very first paint, not only after the first keystroke or
  // the first tap discovers it the hard way.
  refreshSendState(shell!);
  refreshConversationRegions(shell!, pane === 'spawned');
  // Pinned last, once every conversation region is back on screen. The tail
  // is the column's one flexible child, so it shrinks by exactly the height
  // of the composer and the sliders when those reappear; a pin written before
  // that point lands the newest records that many pixels below the fold.
  // Measured in WebKit at iPhone metrics: 225px short, the controls' height.
  if (returningToConversation) {
    const tail = shell!.querySelector('.trace-tail') as HTMLElement;
    tail.scrollTop = tail.scrollHeight;
  }
}

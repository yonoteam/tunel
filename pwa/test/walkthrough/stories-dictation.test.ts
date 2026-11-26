// @vitest-environment jsdom
import { test, expect } from 'vitest';
import { binariesBuilt, type Stack } from './server.js';
import { walkthroughCanRun } from './prerequisites.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { installDeterministicMicrophone } from './fixtures/fake-media.js';
import { testWindow } from '../helpers/test-window.js';
import { DICTATION_MARKER } from '../../src/dictation.js';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { EditorView } from '@codemirror/view';
import { editorIn } from '../../src/views/editor-screen.js';

const required = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, required));
const PREFIX = 'Please compare ';
const ORIGINAL = '/srv/old/result';
const SUFFIX = ' with the equation later.';
const PARTIAL = 'x squared plus y squared';
const FINAL = 'x squared plus y squared equals r squared';

/** The composer's microphone acts on pointerdown: the first tap starts and
 * the next one stops. */
function pointer(type: string, pointerId = 41): PointerEvent {
  const event = new MouseEvent(type, { bubbles: true, cancelable: true, button: 0 }) as PointerEvent;
  Object.defineProperties(event, {
    pointerId: { value: pointerId }, isPrimary: { value: true }, button: { value: 0 },
  });
  return event;
}

async function openComposer(phone: Phone, modelId: string) {
  await phone.until('the resident is listed', () => phone.$(`[data-model="${modelId}"]`), 10_000);
  phone.openResident(modelId);
  await phone.until('the composer is open', () => phone.$('[data-chat]'), 10_000);
  return phone.$('[data-chat]') as HTMLTextAreaElement;
}

function seedSelection(phone: Phone): HTMLTextAreaElement {
  const input = phone.$('[data-chat]') as HTMLTextAreaElement;
  phone.typeInto('[data-chat]', PREFIX + ORIGINAL + SUFFIX);
  input.setSelectionRange(PREFIX.length, PREFIX.length + ORIGINAL.length);
  return input;
}

function latestIngress(stack: Stack): string {
  const ingress = stack.asrJournal().filter((entry) => entry.kind === 'start').at(-1)?.ingress_id;
  if (!ingress) throw new Error('the fake ASR journal has no accepted ingress');
  return ingress;
}

async function waitClosed(phone: Phone, stack: Stack, ingress: string): Promise<void> {
  await phone.until('the old ASR ingress is authoritatively closed', async () => {
    const state = await stack.asrState();
    return state.closed.includes(ingress) && !state.active.some((entry) => entry.ingress_id === ingress);
  }, 10_000);
  // A relay reconnect can restate an in-flight Start immediately. Require
  // the same ingress to stay inactive after EOF before declaring cleanup.
  await testWindow(100, 'the closed ASR ingress remains inactive');
  const settled = await stack.asrState();
  expect(settled.closed).toContain(ingress);
  expect(settled.active.some((entry) => entry.ingress_id === ingress)).toBe(false);
}

/** Probe a keystroke because dictation locks by canceling `beforeinput`,
 * rather than setting `readOnly`. */
function typingBlocked(input: HTMLTextAreaElement): boolean {
  const probe = new InputEvent('beforeinput', {
    inputType: 'insertText', data: 'x', cancelable: true, bubbles: true,
  });
  input.dispatchEvent(probe);
  return probe.defaultPrevented;
}

/** The bound limits retries for control-plane registry-lock `busy`, which can occur
 * during resident startup or a sweep and clears after the transaction.
 * Count attempts rather than waiting a fixed interval. */
const CONTROL_PLANE_BUSY_PRESSES = 5;

/** The ASR peer journals Start before answering, distinguishing its busy
 * response from a refusal that never reached the service. */
function asrStarts(stack: Stack): number {
  return stack.asrJournal().filter((entry) => entry.kind === 'start').length;
}

/** The callback holds fixture audio until Start is answered. ASR `busy` is classified as
 * busy only before the control plane counts audio. Under load, audio can
 * overtake the asynchronously read response and convert it to `unavailable`.
 * End the gate on a phone failure, or on an accepted Start outside busy mode,
 * so the deliberate busy scenario does not depend on response timing. */
function speechServiceAnswered(stack: Stack, phone: Phone): () => Promise<void> {
  return async () => {
    const starts = asrStarts(stack);
    const failures = phone.dictationFailures().length;
    await phone.until('the speech service answers the Start before the audio is released', () => {
      if (phone.dictationFailures().length > failures) return true;
      const start = stack.asrJournal().filter((entry) => entry.kind === 'start')[starts];
      return start !== undefined && start.mode !== 'busy';
    }, 15_000);
  };
}

/** Distinguish two `busy` sources. Registry-lock contention refuses before
 * ASR and permits bounded repeated presses. The fake ASR busy mode journals
 * Start and allows one retry after `onBusy`. A second ASR busy or any
 * non-busy failure must fail immediately. */
async function pressWithBusyRetry(
  stack: Stack,
  phone: Phone,
  button: HTMLButtonElement,
  what: string,
  ready: () => boolean,
  pointerId = 41,
  onBusy?: () => Promise<void>,
): Promise<void> {
  let asrBusy = 0;
  let controlPlaneBusy = 0;
  for (;;) {
    const failuresBefore = phone.dictationFailures().length;
    const startsBefore = asrStarts(stack);
    button.dispatchEvent(pointer('pointerdown', pointerId));
    button.dispatchEvent(pointer('pointerup', pointerId));
    await phone.until(what, () =>
      ready() || phone.dictationFailures().length > failuresBefore, 15_000);
    if (ready()) return;
    const failure = phone.dictationFailures().at(-1);
    expect(failure).toMatchObject({ stage: 'admission', reason: 'busy' });
    const reachedAsr = asrStarts(stack) > startsBefore;
    if (reachedAsr && asrBusy > 0) throw new Error('dictation admission stayed busy after one retry');
    if (!reachedAsr && controlPlaneBusy >= CONTROL_PLANE_BUSY_PRESSES) {
      throw new Error(`the control plane answered busy on ${controlPlaneBusy + 1} presses in a row`);
    }
    await phone.until('the retryable busy attempt releases the microphone', () => {
      const input = phone.$('[data-chat]') as HTMLTextAreaElement;
      return !typingBlocked(input) && !button.hasAttribute('data-recording');
    }, 10_000);
    if (!reachedAsr) {
      controlPlaneBusy += 1;
      continue;
    }
    asrBusy += 1;
    await onBusy?.();
  }
}

async function dictate(stack: Stack, phone: Phone, expected = FINAL, onBusy?: () => Promise<void>): Promise<void> {
  const button = phone.$('[data-dictate]') as HTMLButtonElement;
  await pressWithBusyRetry(stack, phone, button, 'the recording ring and live partial appear', () =>
    button.hasAttribute('data-recording')
      && (phone.$('[data-chat]') as HTMLTextAreaElement).value
        === DICTATION_MARKER + PREFIX + PARTIAL + SUFFIX,
  41, onBusy);
  // Recording is shown on the button alone.
  expect(phone.$('[data-dictation-status]')!.textContent).toBe('');
  button.dispatchEvent(pointer('pointerdown', 43));
  expect(button.hasAttribute('data-recording')).toBe(false);
  await phone.until('the final replaces the partial and the composer unlocks', () => {
    const input = phone.$('[data-chat]') as HTMLTextAreaElement;
    return input.value === DICTATION_MARKER + PREFIX + expected + SUFFIX && !typingBlocked(input)
      && !button.hasAttribute('data-recording');
  }, 15_000);
}

runIf('dictation crosses the real stack, marks its provenance, preserves context, and never auto-sends', async () => {
  const microphone = installDeterministicMicrophone();
  try {
    await story('dictation-primary', async (stack) => {
      const modelId = await stack.startResident('alpha');
      const phone = new Phone(stack);
      microphone.holdAudioUntil(speechServiceAnswered(stack, phone));
      await phone.open();
      await openComposer(phone, modelId);
      const input = seedSelection(phone);
      let busyRetries = 0;
      await dictate(stack, phone, FINAL, async () => {
        busyRetries += 1;
        await waitClosed(phone, stack, latestIngress(stack));
        await stack.setAsrMode('ordinary');
      });
      expect(busyRetries).toBe(1);
      expect(stack.asrJournal().filter((entry) => entry.kind === 'start').map((entry) => entry.mode))
        .toEqual(['busy', 'ordinary']);
      expect(input.value.startsWith(DICTATION_MARKER + PREFIX)).toBe(true);
      expect(input.value.endsWith(SUFFIX)).toBe(true);
      const beforeSend = phone.frames(`trace/${modelId}`);
      expect(beforeSend.some((frame) => JSON.stringify(frame.body).includes(PARTIAL))).toBe(false);
      expect(beforeSend.some((frame) => JSON.stringify(frame.body).includes(FINAL))).toBe(false);
      expect(beforeSend.some((frame) => (frame.body as { type?: unknown } | null)?.type === 'user')).toBe(false);
      expect(stack.asrJournal().map((entry) => entry.kind)).toEqual(
        expect.arrayContaining(['start', 'append', 'finish']),
      );

      await phone.untilTakesMessages(modelId);
      phone.slide('[data-send]');
      await phone.until('the settled draft alone is echoed after explicit Send', () =>
        // The helper `Phone.screen()` reads textContent, which omits the
        // marker's rendered line break. The textarea, frame and harness
        // input retain its newline byte.
        phone.screen().includes(
          `echo: ${DICTATION_MARKER.trimEnd()}${PREFIX}${FINAL}${SUFFIX}`,
        ), 20_000);
      const userRecords = phone.frames(`trace/${modelId}`).filter((frame) => {
        const body = frame.body as { type?: unknown } | null;
        return body?.type === 'user';
      });
      expect(userRecords).toHaveLength(1);
    }, { asrMode: 'busy' });
  } finally { microphone.restore(); }
}, 120_000);

runIf('permission denial has no ring, admission, or draft mutation', async () => {
  const microphone = installDeterministicMicrophone({ denied: true });
  try {
    await story('dictation-denied', async (stack) => {
      const modelId = await stack.startResident('beta');
      const phone = new Phone(stack); await phone.open(); await openComposer(phone, modelId);
      const input = seedSelection(phone);
      const button = phone.$('[data-dictate]') as HTMLButtonElement;
      button.dispatchEvent(pointer('pointerdown'));
      await phone.until('permission denial is named', () => phone.screen().includes('Microphone access is off.'));
      expect(button.hasAttribute('data-recording')).toBe(false);
      expect(input.value).toBe(PREFIX + ORIGINAL + SUFFIX);
      expect(stack.asrJournal()).toEqual([]);
    }, { asrMode: 'ordinary' });
  } finally { microphone.restore(); }
}, 120_000);

runIf('busy and no-speech outcomes leave an editable honest draft and the next request completes', async () => {
  const microphone = installDeterministicMicrophone();
  try {
    await story('dictation-outcomes', async (stack) => {
      const modelId = await stack.startResident('gamma');
      const phone = new Phone(stack);
      microphone.holdAudioUntil(speechServiceAnswered(stack, phone));
      await phone.open(); await openComposer(phone, modelId);
      let input = seedSelection(phone);
      const button = phone.$('[data-dictate]') as HTMLButtonElement;
      await pressWithBusyRetry(stack, phone, button, 'the busy request reaches the speech service', () =>
        asrStarts(stack) > 0);
      await phone.until('busy is reported', () => phone.screen().includes('Transcription failed.'));
      // Check the protocol reason because `unavailable` uses the same visible sentence.
      expect(phone.dictationFailures().at(-1)).toMatchObject({ stage: 'admission', reason: 'busy' });
      expect(typingBlocked(input)).toBe(false);
      expect(input.value).toBe(PREFIX + ORIGINAL + SUFFIX);
      await waitClosed(phone, stack, latestIngress(stack));
      // Release audio without a gate for presses ended immediately after recording starts.
      microphone.holdAudioUntil(null);

      await stack.setAsrMode('no-speech');
      input = seedSelection(phone);
      await pressWithBusyRetry(stack, phone, button, 'recording starts', () =>
        button.hasAttribute('data-recording'), 42);
      button.dispatchEvent(pointer('pointerdown', 44));
      await phone.until('a contradictory no-speech final keeps the visible partial', () =>
        phone.screen().includes('Final check failed. Edit the draft if needed.') && !typingBlocked(input));
      expect(input.value).toBe(DICTATION_MARKER + PREFIX + 'x squared plus y squared' + SUFFIX);
      expect(input.selectionStart).toBe(
        DICTATION_MARKER.length + PREFIX.length + 'x squared plus y squared'.length,
      );
      expect(input.selectionEnd).toBe(input.selectionStart);
      await waitClosed(phone, stack, latestIngress(stack));

      await stack.setAsrMode('ordinary');
      seedSelection(phone);
      await dictate(stack, phone);
    }, { asrMode: 'busy' });
  } finally { microphone.restore(); }
}, 150_000);

runIf('changing the next fake-ASR mode cannot rewrite an accepted request', async () => {
  const microphone = installDeterministicMicrophone();
  try {
    await story('dictation-mode-snapshot', async (stack) => {
      const modelId = await stack.startResident('mode-snapshot');
      const phone = new Phone(stack); await phone.open(); await openComposer(phone, modelId);
      const input = seedSelection(phone);
      const button = phone.$('[data-dictate]') as HTMLButtonElement;
      await pressWithBusyRetry(stack, phone, button, 'request A is accepted in held mode', () =>
        stack.asrJournal().some((entry) => entry.kind === 'append'));
      const ingress = latestIngress(stack);
      await stack.setAsrMode('ordinary');
      button.dispatchEvent(pointer('pointerdown', 45));
      await phone.until('request A Finish is held despite changing request B mode', () =>
        stack.asrJournal().some((entry) => entry.ingress_id === ingress && entry.kind === 'finish'));
      await testWindow(100, 'a dynamic mode would have completed request A');
      // Keep the composer locked while request A is held in finalization.
      expect(typingBlocked(input)).toBe(true);
      expect(input.value).toBe(PREFIX + ORIGINAL + SUFFIX);
      expect((await stack.asrState()).active).toContainEqual(
        expect.objectContaining({ ingress_id: ingress, mode: 'held', finished: true }),
      );
      await stack.releaseAsr(ingress);
      await phone.until('targeted release completes request A', () =>
        !typingBlocked(input) && input.value === DICTATION_MARKER + PREFIX + FINAL + SUFFIX);
      await waitClosed(phone, stack, ingress);

      seedSelection(phone);
      await dictate(stack, phone);
      const starts = stack.asrJournal().filter((entry) => entry.kind === 'start');
      expect(starts.at(-1)?.mode).toBe('ordinary');
    }, { asrMode: 'held' });
  } finally { microphone.restore(); }
}, 150_000);

runIf('a Direct result sent while Noise is down is not replayed and a later request completes', async () => {
  const microphone = installDeterministicMicrophone();
  try {
    await story('dictation-link-loss', async (stack) => {
      const modelId = await stack.startResident('delta');
      const phone = new Phone(stack); await phone.open(); await openComposer(phone, modelId);
      const input = seedSelection(phone);
      const button = phone.$('[data-dictate]') as HTMLButtonElement;
      await pressWithBusyRetry(stack, phone, button, 'the held request has uploaded audio', () =>
        stack.asrJournal().some((entry) => entry.kind === 'append'));
      const ingress = latestIngress(stack);
      expect(button.hasAttribute('data-recording')).toBe(true);
      const liveBefore = phone.connectionTransitions('live');
      phone.takeLinkDown();
      await phone.until('the production connection reports reconnecting', () =>
        phone.connectionState() === 'reconnecting', 10_000);
      await stack.sendAsrPartial(ingress);
      await phone.until('ASR emitted the non-durable partial while Noise was down', () =>
        stack.asrJournal().some((entry) => entry.ingress_id === ingress && entry.kind === 'partial-sent'));
      expect(input.value).toBe(PREFIX + ORIGINAL + SUFFIX);

      phone.restoreLink();
      await phone.until('a fresh production Noise session is live', () =>
        phone.connectionTransitions('live') > liveBefore, 20_000);
      await testWindow(250, 'a retained Direct result would replay immediately after live');
      expect(input.value).toBe(PREFIX + ORIGINAL + SUFFIX);
      expect(phone.screen()).not.toContain(PARTIAL);
      // Lifting or losing the pointer no longer ends a recording. Leaving
      // the conversation does.
      button.dispatchEvent(pointer('pointercancel'));
      expect(button.hasAttribute('data-recording')).toBe(true);
      phone.tap('[data-back]');
      await waitClosed(phone, stack, ingress);

      await stack.setAsrMode('ordinary');
      await openComposer(phone, modelId);
      seedSelection(phone);
      await dictate(stack, phone);
      const starts = stack.asrJournal().filter((entry) => entry.kind === 'start');
      expect(starts.length).toBeGreaterThanOrEqual(2);
    }, { asrMode: 'held' });
  } finally { microphone.restore(); }
}, 150_000);

runIf('navigation after accepted Finish ignores a lost cancel and the next request is admitted', async () => {
  const microphone = installDeterministicMicrophone();
  try {
    await story('dictation-lost-cancel', async (stack) => {
      const modelId = await stack.startResident('epsilon');
      const phone = new Phone(stack); await phone.open(); await openComposer(phone, modelId);
      const input = seedSelection(phone);
      const button = phone.$('[data-dictate]') as HTMLButtonElement;
      await pressWithBusyRetry(stack, phone, button, 'partial arrives', () => input.value.includes(PARTIAL));
      button.dispatchEvent(pointer('pointerdown', 45));
      await phone.until('Finish reaches ASR', () => stack.asrJournal().some((entry) => entry.kind === 'finish'));
      const ingress = latestIngress(stack);
      phone.tap('[data-back]');
      await waitClosed(phone, stack, ingress);
      const oldValue = input.value;
      const focus = document.activeElement;
      const late = await stack.sendLateAsr(ingress);
      expect(late).toEqual({ sent: false, closed: true });
      expect(stack.asrJournal()).toContainEqual(expect.objectContaining({
        ingress_id: ingress, kind: 'late-rejected',
      }));
      await testWindow(100, 'a rejected late terminal has no later DOM effect');
      expect(input.value).toBe(oldValue);
      expect(document.activeElement).toBe(focus);
      await stack.setAsrMode('ordinary');
      await openComposer(phone, modelId);
      seedSelection(phone);
      await dictate(stack, phone);
      expect((phone.$('[data-chat]') as HTMLTextAreaElement).value)
        .toBe(DICTATION_MARKER + PREFIX + FINAL + SUFFIX);
    }, { asrMode: 'ignore-cancel' });
  } finally { microphone.restore(); }
}, 150_000);

runIf('a hung final reaches the shipped deadline, unlocks, and does not consume the next admission', async () => {
  const microphone = installDeterministicMicrophone();
  try {
    await story('dictation-hung-final', async (stack) => {
      const modelId = await stack.startResident('zeta');
      const phone = new Phone(stack); await phone.open(); await openComposer(phone, modelId);
      const input = seedSelection(phone);
      const button = phone.$('[data-dictate]') as HTMLButtonElement;
      await pressWithBusyRetry(stack, phone, button, 'the partial arrives before the hung final', () =>
        input.value.includes(PARTIAL));
      button.dispatchEvent(pointer('pointerdown', 45));
      await phone.until('the real final deadline unlocks the composer', () =>
        !typingBlocked(input) && phone.screen().includes('Final check timed out.'), 35_000);
      expect(input.value).toBe(DICTATION_MARKER + PREFIX + PARTIAL + SUFFIX);
      const ingress = latestIngress(stack);
      await waitClosed(phone, stack, ingress);
      const value = input.value;
      const status = phone.$('[data-dictation-status]')?.textContent;
      const focus = document.activeElement;
      expect(await stack.sendLateAsr(ingress)).toEqual({ sent: false, closed: true });
      expect(stack.asrJournal()).toContainEqual(expect.objectContaining({
        ingress_id: ingress, kind: 'late-rejected',
      }));
      await testWindow(100, 'the timed-out request cannot mutate after its late terminal');
      expect(input.value).toBe(value);
      expect(phone.$('[data-dictation-status]')?.textContent).toBe(status);
      expect(document.activeElement).toBe(focus);

      await stack.setAsrMode('ordinary');
      seedSelection(phone);
      await dictate(stack, phone);
    }, { asrMode: 'hung-final' });
  } finally { microphone.restore(); }
}, 180_000);

runIf('Stop crosses real Noise while the ASR response is deliberately held', async () => {
  const microphone = installDeterministicMicrophone();
  try {
    await story('dictation-stop-isolation', async (stack) => {
      const modelId = await stack.startResident('eta');
      const phone = new Phone(stack); await phone.open(); await openComposer(phone, modelId);
      seedSelection(phone);
      const button = phone.$('[data-dictate]') as HTMLButtonElement;
      await pressWithBusyRetry(stack, phone, button, 'the microphone is genuinely recording while ASR is held', () =>
        button.hasAttribute('data-recording')
          && stack.asrJournal().some((entry) => entry.kind === 'start'));
      const ingress = latestIngress(stack);
      expect((await stack.asrState()).active.some((entry) => entry.ingress_id === ingress)).toBe(true);

      phone.slide('[data-stop]');
      await phone.until('the correlated Stop acknowledgement arrives under ASR pressure', () =>
        phone.$('[data-stop-result="stopped"]'), 30_000);
      expect(stack.registryState(modelId)).toBe('stopped');
      const stateAtAck = await stack.asrState();
      expect(stateAtAck.active.some((entry) => entry.ingress_id === ingress)).toBe(true);
      expect(stack.asrJournal().some((entry) => entry.ingress_id === ingress
        && ['cancel', 'closed', 'finish'].includes(entry.kind))).toBe(false);
    }, { asrMode: 'held' });
  } finally { microphone.restore(); }
}, 150_000);

runIf('an invalidated real bearer fails visibly and leaves the selected draft editable', async () => {
  const microphone = installDeterministicMicrophone();
  try {
    await story('dictation-invalid-bearer', async (stack) => {
      const modelId = await stack.startResident('theta');
      const phone = new Phone(stack); await phone.open(); await openComposer(phone, modelId);
      const input = seedSelection(phone);
      const button = phone.$('[data-dictate]') as HTMLButtonElement;
      await pressWithBusyRetry(stack, phone, button, 'the real bearer is admitted before invalidation', () =>
        button.hasAttribute('data-recording')
          && stack.asrJournal().some((entry) => entry.kind === 'append'));
      await stack.restartControlPlane();
      button.dispatchEvent(pointer('pointerdown', 45));
      await phone.until('the normal capability route reports the invalidated bearer', () =>
        !typingBlocked(input) && phone.screen().includes('Transcription failed.'), 20_000);
      expect(input.value).toBe(PREFIX + ORIGINAL + SUFFIX);
      expect(button.hasAttribute('data-recording')).toBe(false);
    }, { asrMode: 'held' });
  } finally { microphone.restore(); }
}, 150_000);

runIf('the editor microphone types at the cursor without focusing the editor or marking the words', async () => {
  const microphone = installDeterministicMicrophone();
  try {
    await story('dictation-editor', async (stack) => {
      const dir = path.join(stack.dir, 'work', 'iota');
      mkdirSync(dir, { recursive: true });
      const BEFORE = 'Notes: ';
      const AFTER = '\nend\n';
      writeFileSync(path.join(dir, 'notes.txt'), BEFORE + AFTER);
      const modelId = await stack.startResident('iota');
      const phone = new Phone(stack);
      microphone.holdAudioUntil(speechServiceAnswered(stack, phone));
      await phone.open();
      await openComposer(phone, modelId);
      phone.tap(`[data-open-files="${modelId}"]`);
      await phone.until('notes.txt is listed', () => phone.$('[data-entry="notes.txt"]'), 15_000);
      phone.tap('[data-entry="notes.txt"] .rowhit');
      await phone.until('the file is in the editor', () =>
        editorIn(phone.root, modelId, 'notes.txt')?.text() === BEFORE + AFTER, 15_000);
      const editor = editorIn(phone.root, modelId, 'notes.txt')!;
      const view = EditorView.findFromDOM(phone.$('.cm-editor') as HTMLElement)!;
      view.dispatch({ selection: { anchor: BEFORE.length } });
      const mic = phone.$('.edit-bar [data-dictate]') as HTMLButtonElement;
      const status = phone.$('.edit-bar [data-dictation-status]') as HTMLElement;
      await phone.until('the microphone takes a tap', () => !mic.disabled, 10_000);

      // The editor's microphone acts on pointerup. Registry-lock contention
      // can refuse a first tap as busy, as for the composer.
      for (let taps = 0; ; taps += 1) {
        const failures = phone.dictationFailures().length;
        const down = pointer('pointerdown', 51 + taps);
        mic.dispatchEvent(down);
        expect(down.defaultPrevented).toBe(true);
        mic.dispatchEvent(pointer('pointerup', 51 + taps));
        await phone.until('the partial lands at the cursor', () =>
          editor.text() === BEFORE + PARTIAL + AFTER || phone.dictationFailures().length > failures, 15_000);
        if (editor.text() === BEFORE + PARTIAL + AFTER) break;
        expect(phone.dictationFailures().at(-1)).toMatchObject({ stage: 'admission', reason: 'busy' });
        if (taps >= CONTROL_PLANE_BUSY_PRESSES) throw new Error('dictation admission stayed busy');
        await phone.until('the busy attempt releases the microphone', () =>
          !mic.hasAttribute('data-recording') && !mic.hasAttribute('data-dictation-busy'), 10_000);
      }
      expect(mic.hasAttribute('data-recording')).toBe(true);
      expect(status.textContent).toBe('');
      expect(view.hasFocus).toBe(false);

      mic.dispatchEvent(pointer('pointerdown', 70));
      mic.dispatchEvent(pointer('pointerup', 70));
      await phone.until('the final replaces the partial', () =>
        editor.text() === BEFORE + FINAL + AFTER && !mic.hasAttribute('data-dictation-busy'), 15_000);
      expect(editor.text()).not.toContain(DICTATION_MARKER.trim());
      expect(editor.selection()).toEqual({ from: BEFORE.length + FINAL.length, to: BEFORE.length + FINAL.length });
      expect(view.hasFocus).toBe(false);
      expect(status.textContent).toBe('');

      // Back is the save: the dictated words reach the file as they are.
      phone.tap('[data-file-back]');
      await phone.until('the dictated words are saved', () =>
        readFileSync(path.join(dir, 'notes.txt'), 'utf8') === BEFORE + FINAL + AFTER, 15_000);
    }, { asrMode: 'ordinary' });
  } finally { microphone.restore(); }
}, 120_000);

runIf('leaving the editor during a recording ends it and its unchecked words never reach the file', async () => {
  const microphone = installDeterministicMicrophone();
  try {
    await story('dictation-editor-leave', async (stack) => {
      const dir = path.join(stack.dir, 'work', 'kappa');
      mkdirSync(dir, { recursive: true });
      const TEXT = 'Notes: \nend\n';
      writeFileSync(path.join(dir, 'notes.txt'), TEXT);
      const modelId = await stack.startResident('kappa');
      const phone = new Phone(stack);
      microphone.holdAudioUntil(speechServiceAnswered(stack, phone));
      await phone.open();
      await openComposer(phone, modelId);
      phone.tap(`[data-open-files="${modelId}"]`);
      await phone.until('notes.txt is listed', () => phone.$('[data-entry="notes.txt"]'), 15_000);
      phone.tap('[data-entry="notes.txt"] .rowhit');
      await phone.until('the file is in the editor', () =>
        editorIn(phone.root, modelId, 'notes.txt')?.text() === TEXT, 15_000);
      const editor = editorIn(phone.root, modelId, 'notes.txt')!;
      EditorView.findFromDOM(phone.$('.cm-editor') as HTMLElement)!.dispatch({ selection: { anchor: 7 } });
      const mic = phone.$('.edit-bar [data-dictate]') as HTMLButtonElement;
      await phone.until('the microphone takes a tap', () => !mic.disabled, 10_000);
      for (let taps = 0; ; taps += 1) {
        const failures = phone.dictationFailures().length;
        mic.dispatchEvent(pointer('pointerdown', 81 + taps));
        mic.dispatchEvent(pointer('pointerup', 81 + taps));
        await phone.until('the partial lands at the cursor', () =>
          editor.text().includes(PARTIAL) || phone.dictationFailures().length > failures, 15_000);
        if (editor.text().includes(PARTIAL)) break;
        expect(phone.dictationFailures().at(-1)).toMatchObject({ stage: 'admission', reason: 'busy' });
        if (taps >= CONTROL_PLANE_BUSY_PRESSES) throw new Error('dictation admission stayed busy');
        await phone.until('the busy attempt releases the microphone', () =>
          !mic.hasAttribute('data-recording') && !mic.hasAttribute('data-dictation-busy'), 10_000);
      }
      const ingress = latestIngress(stack);

      phone.tap('[data-file-back]');
      await phone.until('the folder is back on screen', () => phone.$('[data-entry="notes.txt"]'), 15_000);
      await waitClosed(phone, stack, ingress);
      // The leave found nothing typed: the file is as it was, and no save was asked.
      expect(readFileSync(path.join(dir, 'notes.txt'), 'utf8')).toBe(TEXT);
      expect(phone.screen()).not.toContain('This file was not saved.');
    }, { asrMode: 'ordinary' });
  } finally { microphone.restore(); }
}, 120_000);

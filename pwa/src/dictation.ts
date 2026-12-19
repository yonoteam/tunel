import { startPcmCapture, type CaptureSession } from './audio-capture.js';
import { DictationTransport, type DictationConn } from './dictation-transport.js';
import type { ConnEvent } from './connection/conn.js';
import { startMicDiagnostics, type MicObserver } from './diagnostics/sources.js';
import type { MicCause } from './diagnostics/schema.js';
// Types only: the editor module is loaded at run time (`/editor.js`).
import type { EditorHandle } from './editor/editor.js';

export type DictationState = 'idle' | 'acquiring-permission' | 'recording' | 'finalizing';

/** Where dictated words go: the chat composer, or the file editor. The
 *  composer's words carry the dictation marker. The editor's words land at
 *  its cursor as they are, without focusing it. */
export type DictationTarget = {
  kind: 'composer';
  shell: HTMLElement;
  input: HTMLTextAreaElement;
  button: HTMLButtonElement;
  status: HTMLElement;
  refreshSendState?: () => void;
} | {
  kind: 'editor';
  /** The editor's own host element: it leaves the page with the editor. */
  shell: HTMLElement;
  editor: EditorHandle;
  button: HTMLButtonElement;
  status: HTMLElement;
};

/** What the screen shows now, for deciding whether a recording outlives a
 *  redraw. An editor surface names the editor that is on screen. */
export type DictationSurface =
  | { kind: 'composer'; modelId: string }
  | { kind: 'editor'; modelId: string; editor: EditorHandle | null };

/** Whether the editor under `host` takes text: a file saving, in conflict,
 *  or stopped loading is read-only, and the editor
 *  marks its content as not editable then. */
export function editorTakesText(host: HTMLElement): boolean {
  const content = host.querySelector('.cm-content');
  return content !== null && content.getAttribute('contenteditable') !== 'false';
}

/** Editor positions count a line break as one character, whichever
 *  separator the file uses. */
function editorLength(text: string): number {
  return text.replace(/\r\n/g, '\n').length;
}

interface TransportLike {
  begin(leftContext: string, rightContext: string): string;
  acceptReady(token: string): void;
  append(bytes: Uint8Array): void;
  finish(): Promise<void>;
  cancel(): Promise<void>;
  settle(): void;
}

export interface DictationSession {
  readonly modelId: string;
  readonly requestId: string;
  readonly selectionStart: number;
  readonly selectionEnd: number;
  readonly prefix: string;
  readonly suffix: string;
  readonly selectedOriginal: string;
  /** Editor target only: how much of the editor the span takes now, in
   *  editor positions, from `selectionStart`: the selected text at first,
   *  then the words being heard. */
  editorSpan: number;
  /** Editor target only: the words in the span, kept out of Undo, or null
   *  while the span holds the selected text. */
  editorShown: string | null;
  /** Editor target only: the words were written as one change Undo takes
   *  back whole. */
  editorCommitted: boolean;
  latestSpan: string;
  latestRevision: number;
  hasPartial: boolean;
  durationMs: number;
  uploadSeq: number;
  finalDeadline: ReturnType<typeof setTimeout> | null;
}

interface Attempt {
  generation: number;
  modelId: string;
  requestId: string;
  target: DictationTarget;
  /** Cancel typing while dictation modifies the draft. Null when unlocked. */
  blockTyping: ((event: Event) => void) | null;
  /** Editor target only: holds undo and redo from a keyboard. */
  blockHistoryKeys: ((event: KeyboardEvent) => void) | null;
  capture: CaptureSession | null;
  transport: TransportLike | null;
  session: DictationSession | null;
  chunks: Uint8Array[];
  firstPcm: boolean;
  acceptingPcm: boolean;
  finishStarted: boolean;
  captureCleanupStarted: boolean;
  terminal: boolean;
  releasedPending: boolean;
  mayReportPermissionOutcome: boolean;
  startedAt: number;
  ceiling: ReturnType<typeof setTimeout> | null;
  progress: ReturnType<typeof setInterval> | null;
  removeListeners: () => void;
  /** Present only while a diagnostics recording runs. */
  mic: MicObserver | undefined;
}

interface ControllerOptions {
  conn: DictationConn;
  capture?: (onChunk: (bytes: Uint8Array) => void, observe?: MicObserver) => Promise<CaptureSession>;
  createTransport?: (options: { modelId: string; requestId: string; conn: DictationConn }) => TransportLike;
  requestId?: () => string;
  now?: () => number;
  visibilityDocument?: Document;
}

const CONTEXT_BYTES = 4_096;
const RECORDING_MS = 120_000;
export const DICTATION_MARKER = '[Dictation: typos possible]\n';
// The server’s inference deadline is 30 seconds. Allow its typed timeout
// to cross both links before the device’s deadline expires.
const FINAL_MS = 32_000;

function requestId(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, '0')).join('');
}

/** The function retains the context nearest the insertion point without returning malformed
 * UTF-8 when the byte ceiling lands in the middle of a multi-byte character. */
export function boundedContext(value: string, side: 'left' | 'right'): string {
  const encoded = new TextEncoder().encode(value);
  if (encoded.byteLength <= CONTEXT_BYTES) return value;
  const decoder = new TextDecoder('utf-8', { fatal: true });
  if (side === 'left') {
    for (let start = encoded.byteLength - CONTEXT_BYTES; start < encoded.byteLength; start += 1) {
      try { return decoder.decode(encoded.subarray(start)); } catch { /* next code-point boundary */ }
    }
  } else {
    for (let end = CONTEXT_BYTES; end > 0; end -= 1) {
      try { return decoder.decode(encoded.subarray(0, end)); } catch { /* previous boundary */ }
    }
  }
  return '';
}

export class DictationController {
  state: DictationState = 'idle';
  private active: Attempt | null = null;
  private generation = 0;
  private disposed = false;
  private readonly releasedOutcomes = new Set<Attempt>();
  private readonly capture: NonNullable<ControllerOptions['capture']>;
  private readonly createTransport: NonNullable<ControllerOptions['createTransport']>;
  private readonly makeRequestId: () => string;
  private readonly now: () => number;
  private readonly visibilityDocument: Document;

  constructor(private readonly options: ControllerOptions) {
    this.capture = options.capture ?? ((onChunk, observe) => startPcmCapture(onChunk, undefined, observe));
    this.createTransport = options.createTransport
      ?? ((transportOptions) => new DictationTransport(transportOptions));
    this.makeRequestId = options.requestId ?? requestId;
    this.now = options.now ?? (() => Date.now());
    this.visibilityDocument = options.visibilityDocument ?? document;
  }

  /** The first tap starts recording and the next one finishes it. A tap
   *  while the microphone is still being prepared stops it before any
   *  sound is sent. Starts all gesture-sensitive microphone work before
   *  returning. */
  tap(modelId: string, target: DictationTarget, event: PointerEvent): void {
    if (this.disposed || !event.isPrimary || event.button !== 0) return;
    event.preventDefault();
    const active = this.active;
    if (active) {
      if (active.target.button === target.button && this.state === 'recording') {
        this.finish(active);
        return;
      }
      if (active.target.button === target.button && this.state === 'acquiring-permission') {
        this.releaseWhileAcquiring(active);
        return;
      }
      // The last words are being checked: a tap on the same button is a
      // repeat of the stop, and the button already shows the work.
      if (active.target.button === target.button) return;
      this.setStatus(target, 'Transcription is busy.');
      return;
    }
    if (target.kind === 'editor' && !editorTakesText(target.shell)) return;
    this.invalidateReleasedOutcomes();

    const attempt: Attempt = {
      generation: ++this.generation, modelId, requestId: this.makeRequestId(), target,
      blockTyping: null, blockHistoryKeys: null,
      capture: null, transport: null, session: null, chunks: [], firstPcm: false, acceptingPcm: true,
      finishStarted: false, captureCleanupStarted: false, terminal: false,
      releasedPending: false, mayReportPermissionOutcome: true,
      startedAt: 0, ceiling: null, progress: null,
      removeListeners: () => {}, mic: undefined,
    };
    this.active = attempt;
    this.state = 'acquiring-permission';
    target.button.setAttribute('aria-pressed', 'true');
    target.button.toggleAttribute('data-dictation-busy', true);
    this.setStatus(target, '');
    attempt.removeListeners = this.listen(attempt);
    // Synchronous and read-only: it notes focus and activation as the tap
    // left them, and nothing when no diagnostics recording runs.
    attempt.mic = startMicDiagnostics(target.button.ownerDocument, target.kind, this.typingSurface(target));

    // Do not move this call behind an await or a promise callback: iOS binds
    // AudioContext resume and getUserMedia permission to this pointer gesture.
    let starting: Promise<CaptureSession>;
    try {
      starting = this.capture((bytes) => this.onPcm(attempt, bytes), attempt.mic);
    } catch (cause) {
      this.startFailed(attempt, cause);
      return;
    }
    void starting.then((capture) => {
      if (attempt.releasedPending) {
        void capture.cancel().catch(() => {}).then(() => {
          this.reportReleasedPermission(attempt, '');
        });
        return;
      }
      if (!this.current(attempt)) { void capture.cancel(); return; }
      attempt.capture = capture;
      this.observeInterruption(attempt);
      this.maybeStartRecording(attempt);
    }, (cause) => {
      if (attempt.releasedPending) {
        const denied = cause instanceof DOMException
          && (cause.name === 'NotAllowedError' || cause.name === 'SecurityError');
        this.reportReleasedPermission(attempt,
          denied ? 'Microphone access is off.' : 'Recording could not start.');
        return;
      }
      this.startFailed(attempt, cause);
    });
  }

  accept(event: ConnEvent): void {
    if (event.kind !== 'dictation-ready' && event.kind !== 'dictation-partial'
      && event.kind !== 'dictation-final' && event.kind !== 'dictation-failed') return;
    const attempt = this.active;
    const session = attempt?.session;
    if (!attempt || !session || attempt.terminal
      || event.modelId !== session.modelId || event.requestId !== session.requestId) return;

    if (event.kind === 'dictation-ready') {
      attempt.transport?.acceptReady(event.token);
      return;
    }
    // The editor left the page under the recording (its file was read
    // again, or another one opened): its words have nowhere to go.
    if (attempt.target.kind === 'editor' && !this.validTarget(attempt)) {
      this.cancel(attempt, '', false, 'target');
      return;
    }
    if (event.kind === 'dictation-partial') {
      if (event.revision <= session.latestRevision) return;
      session.latestRevision = event.revision;
      session.latestSpan = event.text;
      session.hasPartial = true;
      this.applySpan(attempt, event.text);
      return;
    }
    if (event.kind === 'dictation-final') {
      if (event.revision <= session.latestRevision) return;
      session.latestRevision = event.revision;
      session.latestSpan = event.text;
      this.applySpan(attempt, event.text, true);
      attempt.transport?.settle();
      if (this.state === 'recording') this.completeAfterCaptureCloses(attempt, '');
      else this.complete(attempt, '');
      return;
    }

    attempt.transport?.settle();
    let status: string;
    if (session.hasPartial) {
      // Keep usable partial text after a terminal failure and report
      // uncertainty instead of erasing the draft.
      status = event.stage === 'final' && event.reason === 'timeout'
        ? 'Final check timed out. Edit the draft if needed.'
        : 'Final check failed. Edit the draft if needed.';
    } else if (event.reason === 'no_speech') {
      this.restoreOriginal(attempt);
      status = 'No speech detected.';
    } else {
      this.restoreOriginal(attempt);
      status = 'Transcription failed. Try again.';
    }
    if (this.state === 'recording') this.completeAfterCaptureCloses(attempt, status);
    else this.complete(attempt, status);
  }

  cancelForNavigation(): void {
    this.invalidateReleasedOutcomes();
    const attempt = this.active;
    if (attempt) this.cancel(attempt, '', false, 'navigation');
  }

  dispose(): void {
    this.invalidateReleasedOutcomes();
    const attempt = this.active;
    if (attempt) this.cancel(attempt, '', false, 'navigation');
    this.disposed = true;
  }

  /** Distinguish a redraw of the surface a recording belongs to from
   * navigation to another resident, screen or file at the app render
   * boundary. */
  belongsTo(surface: DictationSurface | null): boolean {
    if (this.active !== null && !this.onSurface(this.active, surface)) return false;
    // An early stop clears `active`, but the permission outcome can still
    // update the original surface. Include it in route checks so opening the
    // Spawned pane cannot leave a hidden status node eligible for a late write.
    for (const attempt of this.releasedOutcomes) {
      if (attempt.mayReportPermissionOutcome && !this.onSurface(attempt, surface)) return false;
    }
    return true;
  }

  private onSurface(attempt: Attempt, surface: DictationSurface | null): boolean {
    if (surface === null || surface.kind !== attempt.target.kind || surface.modelId !== attempt.modelId) return false;
    return attempt.target.kind !== 'editor' || (surface.kind === 'editor' && surface.editor === attempt.target.editor);
  }

  /** Nothing is held, so lifting or sliding the finger ends nothing. A page
   *  that is hidden stops the recording. */
  private listen(attempt: Attempt): () => void {
    const hidden = () => {
      if (this.visibilityDocument.visibilityState === 'hidden') {
        attempt.removeListeners();
        this.cancel(attempt, 'Recording stopped. Edit the draft if needed.', true, 'hidden');
      }
    };
    this.visibilityDocument.addEventListener('visibilitychange', hidden);
    let removed = false;
    return () => {
      if (removed) return;
      removed = true;
      this.visibilityDocument.removeEventListener('visibilitychange', hidden);
    };
  }

  private onPcm(attempt: Attempt, bytes: Uint8Array): void {
    if (!this.current(attempt) || !attempt.acceptingPcm) return;
    if (!attempt.session) {
      attempt.chunks.push(bytes.slice());
      if (!attempt.firstPcm) attempt.mic?.({ stage: 'first-buffer' });
      attempt.firstPcm = true;
      this.maybeStartRecording(attempt);
      return;
    }
    try {
      attempt.transport!.append(bytes);
      attempt.session.uploadSeq += 1;
    } catch {
      this.cancel(attempt, attempt.session.hasPartial
        ? 'Final check failed. Edit the draft if needed.' : 'Recording stopped. Try again.', true, 'send');
    }
  }

  private maybeStartRecording(attempt: Attempt): void {
    if (!this.current(attempt) || !attempt.capture || !attempt.firstPcm || attempt.session) return;
    if (!this.validTarget(attempt)
      || (attempt.target.kind === 'editor' && !editorTakesText(attempt.target.shell))) {
      this.cancel(attempt, '', false, 'target');
      return;
    }
    const session = this.sample(attempt);
    let begun = false;
    try {
      const transport = this.createTransport({
        modelId: attempt.modelId, requestId: attempt.requestId, conn: this.options.conn,
      });
      transport.begin(boundedContext(session.prefix, 'left'), boundedContext(session.suffix, 'right'));
      begun = true;
      attempt.mic?.({ stage: 'begin', outcome: 'ok' });
      attempt.transport = transport;
      attempt.session = session;
      attempt.startedAt = this.now();
      this.state = 'recording';
      this.lock(attempt, true);
      for (const chunk of attempt.chunks) {
        transport.append(chunk);
        session.uploadSeq += 1;
      }
      attempt.chunks = [];
      attempt.ceiling = setTimeout(() => {
        if (this.current(attempt) && this.state === 'recording') this.finish(attempt);
      }, RECORDING_MS);
      attempt.progress = setInterval(() => {
        if (!this.current(attempt) || this.state !== 'recording') return;
        const fraction = Math.min(1, Math.max(0, (this.now() - attempt.startedAt) / RECORDING_MS));
        attempt.target.button.style.setProperty('--dictation-progress', `${fraction * 360}deg`);
      }, 250);
    } catch (error) {
      // After the start request went out, the failure is the sound queued
      // before it, which could not be sent.
      attempt.mic?.(begun ? { stage: 'cancelled', cause: 'send' } : { stage: 'begin', outcome: 'failed', error });
      void attempt.capture.cancel();
      void attempt.transport?.cancel();
      this.complete(attempt, 'Recording could not start.');
    }
  }

  /** Where the words go, sampled when the first sound arrives. The
   *  context around that point helps the speech service. */
  private sample(attempt: Attempt): DictationSession {
    const base = {
      modelId: attempt.modelId, requestId: attempt.requestId, latestSpan: '', latestRevision: -1,
      hasPartial: false, durationMs: 0, uploadSeq: 0, finalDeadline: null,
      editorShown: null, editorCommitted: false,
    };
    const { target } = attempt;
    if (target.kind === 'editor') {
      // A selection is replaced, as in the composer and as typing does.
      const { from, to } = target.editor.selection();
      // `text()` joins lines with the file's own separator. Context is cut at
      // editor positions, where a line break is one character.
      const flat = target.editor.text().replace(/\r\n/g, '\n');
      return {
        ...base, selectionStart: from, selectionEnd: to, prefix: flat.slice(0, from), suffix: flat.slice(to),
        selectedOriginal: flat.slice(from, to), editorSpan: to - from,
      };
    }
    const { input } = target;
    const start = input.selectionStart ?? input.value.length;
    const end = input.selectionEnd ?? start;
    return {
      ...base, selectionStart: start, selectionEnd: end,
      prefix: input.value.slice(0, start), suffix: input.value.slice(end),
      selectedOriginal: input.value.slice(start, end), editorSpan: 0,
    };
  }

  private finish(attempt: Attempt): void {
    if (!this.current(attempt) || this.state !== 'recording' || attempt.finishStarted
      || !attempt.capture || !attempt.transport || !attempt.session) return;
    attempt.finishStarted = true;
    attempt.removeListeners();
    this.clearRecordingTimers(attempt);
    this.state = 'finalizing';
    this.lock(attempt, false);
    void attempt.capture.stop().then(() => {
      if (!this.current(attempt) || this.state !== 'finalizing') return;
      // The worklet acknowledges stop after the last buffered PCM callback.
      // Stop accepting appends here so pointer release cannot discard that PCM.
      attempt.acceptingPcm = false;
      return attempt.transport!.finish();
    }).then(() => {
      if (!this.current(attempt) || this.state !== 'finalizing') return;
      attempt.session!.finalDeadline = setTimeout(() => {
        if (!this.current(attempt) || this.state !== 'finalizing') return;
        void attempt.transport!.cancel();
        if (!attempt.session!.hasPartial) this.restoreOriginal(attempt);
        this.complete(attempt, 'Final check timed out. Edit the draft if needed.');
      }, FINAL_MS);
    }).catch(() => {
      if (!this.current(attempt)) return;
      void attempt.transport?.cancel();
      if (!attempt.session?.hasPartial) this.restoreOriginal(attempt);
      this.complete(attempt, attempt.session?.hasPartial
        ? 'Final check failed. Edit the draft if needed.' : 'Transcription failed. Try again.');
    });
  }

  private cancel(attempt: Attempt, status: string, mayMutate: boolean, cause: MicCause): void {
    if (!this.current(attempt) || attempt.terminal) return;
    attempt.mic?.({ stage: 'cancelled', cause });
    attempt.terminal = true;
    attempt.acceptingPcm = false;
    attempt.removeListeners();
    this.clearRecordingTimers(attempt);
    this.clearFinalDeadline(attempt);
    if (attempt.session) attempt.session.durationMs = Math.max(0, this.now() - attempt.startedAt);
    void attempt.capture?.cancel();
    void attempt.transport?.cancel();
    if (attempt.session && !attempt.session.hasPartial && mayMutate) this.restoreOriginal(attempt);
    if (mayMutate) this.keepEditorWords(attempt);
    this.unlock(attempt);
    if (mayMutate) this.setStatus(attempt.target, status);
    this.active = null;
    this.state = 'idle';
  }

  private complete(attempt: Attempt, status: string): void {
    if (!this.current(attempt) || attempt.terminal) return;
    attempt.terminal = true;
    attempt.acceptingPcm = false;
    attempt.removeListeners();
    this.clearRecordingTimers(attempt);
    this.clearFinalDeadline(attempt);
    if (attempt.session) attempt.session.durationMs = Math.max(0, this.now() - attempt.startedAt);
    this.keepEditorWords(attempt);
    this.unlock(attempt);
    if (this.validTarget(attempt)) {
      this.setStatus(attempt.target, status);
      // The editor is never focused: that would open the keyboard.
      if (attempt.target.kind === 'composer') attempt.target.input.focus({ preventScroll: true });
    }
    this.active = null;
    this.state = 'idle';
  }

  /** A server can reject a request while capture is still open. Keep retry
   * unavailable until WebKit closes capture: a second AudioContext opened
   * during close can fail even when a later retry succeeds. */
  private completeAfterCaptureCloses(attempt: Attempt, status: string): void {
    if (!this.current(attempt) || attempt.captureCleanupStarted) return;
    attempt.captureCleanupStarted = true;
    attempt.acceptingPcm = false;
    attempt.removeListeners();
    this.clearRecordingTimers(attempt);
    this.clearFinalDeadline(attempt);
    this.state = 'finalizing';
    this.lock(attempt, false);
    const closing = attempt.capture?.cancel() ?? Promise.resolve();
    void closing.catch(() => {}).then(() => {
      if (this.current(attempt)) this.complete(attempt, status);
    });
  }

  private startFailed(attempt: Attempt, cause: unknown): void {
    if (!this.current(attempt)) return;
    const denied = cause instanceof DOMException && (cause.name === 'NotAllowedError' || cause.name === 'SecurityError');
    this.complete(attempt, denied ? 'Microphone access is off.' : 'Recording could not start.');
  }

  private applySpan(attempt: Attempt, span: string, final = false): void {
    const session = attempt.session;
    if (!session || !this.validTarget(attempt)) return;
    const { target } = attempt;
    if (target.kind === 'editor') {
      if (!editorTakesText(target.shell)) {
        // A save or a conflict made the file read-only: the words cannot land.
        this.cancel(attempt, 'Recording stopped. Edit the draft if needed.', true, 'target');
        return;
      }
      if (final) {
        this.commitEditor(attempt, span);
        return;
      }
      target.editor.replaceSpan(session.selectionStart, session.selectionStart + session.editorSpan, span,
        { history: false, cursorAfter: true });
      session.editorSpan = editorLength(span);
      session.editorShown = span;
      return;
    }
    const { input } = target;
    const body = `${session.prefix}${span}${session.suffix}`;
    // Include provenance in editable text visible to both operator and
    // resident. The first partial adds the marker so retained partials, restored
    // drafts, failed sends and later dictation preserve it without extra state.
    // Do not duplicate the marker when adding a second dictated span.
    const markerOffset = body.startsWith(DICTATION_MARKER) ? 0 : DICTATION_MARKER.length;
    input.value = markerOffset === 0 ? body : `${DICTATION_MARKER}${body}`;
    const caret = markerOffset + session.prefix.length + span.length;
    input.setSelectionRange(caret, caret);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  }

  /** Write `words` over the selected text as one change, so one Undo takes
   *  the whole dictation back: the words heard so far are first put back to
   *  the selected text outside the history. */
  private commitEditor(attempt: Attempt, words: string): void {
    const session = attempt.session;
    const { target } = attempt;
    if (!session || target.kind !== 'editor' || session.editorCommitted) return;
    this.restoreOriginal(attempt);
    target.editor.replaceSpan(session.selectionStart, session.selectionStart + session.editorSpan, words,
      { cursorAfter: true });
    session.editorSpan = editorLength(words);
    session.editorShown = words;
    session.editorCommitted = true;
  }

  /** Words kept after a failure become one change Undo takes back. */
  private keepEditorWords(attempt: Attempt): void {
    const session = attempt.session;
    if (attempt.target.kind !== 'editor' || !session || session.editorCommitted || session.editorShown === null
      || !this.validTarget(attempt) || !editorTakesText(attempt.target.shell)) return;
    this.commitEditor(attempt, session.editorShown);
  }

  /** The editor is being left, and its text is about to be read for the
   *  save. Words not yet checked never reach the file. */
  leaveEditor(): void {
    const attempt = this.active;
    if (!attempt || attempt.target.kind !== 'editor') return;
    this.restoreOriginal(attempt);
    this.cancel(attempt, '', false, 'navigation');
  }

  private restoreOriginal(attempt: Attempt): void {
    const session = attempt.session;
    if (!session || !this.validTarget(attempt)) return;
    const { target } = attempt;
    if (target.kind === 'editor') {
      if (session.editorShown === null || session.editorCommitted || !editorTakesText(target.shell)) return;
      target.editor.replaceSpan(session.selectionStart, session.selectionStart + session.editorSpan,
        session.selectedOriginal, { history: false });
      session.editorSpan = editorLength(session.selectedOriginal);
      session.editorShown = null;
      return;
    }
    const { input } = target;
    const restored = `${session.prefix}${session.selectedOriginal}${session.suffix}`;
    const changed = input.value !== restored;
    input.value = restored;
    input.setSelectionRange(session.selectionStart, session.selectionEnd);
    if (changed) input.dispatchEvent(new Event('input', { bubbles: true }));
  }

  private typingSurface(target: DictationTarget): HTMLElement {
    return target.kind === 'composer' ? target.input : target.shell;
  }

  private lock(attempt: Attempt, recording: boolean): void {
    if (!this.validTarget(attempt)) return;
    const { target } = attempt;
    // Changing a focused field to `readOnly` may dismiss the iOS keyboard,
    // and refocusing outside a gesture cannot reopen it. That risk has not
    // been measured on a device. Cancel `beforeinput` without changing the field.
    // IME composition events cannot be cancelled, so `applySpan` overwrites
    // the value left by composition.
    if (!attempt.blockTyping) {
      attempt.blockTyping = (event) => event.preventDefault();
      this.typingSurface(target).addEventListener('beforeinput', attempt.blockTyping, true);
    }
    // Undo and redo from a keyboard act on keydown, which the block above
    // does not see. Under a recording they would move the text under its
    // fixed positions, so they wait for it to end, as the Undo arrow does.
    if (target.kind === 'editor' && !attempt.blockHistoryKeys) {
      attempt.blockHistoryKeys = (event) => {
        if (!(event.ctrlKey || event.metaKey) || event.altKey) return;
        const key = event.key.toLowerCase();
        if (key !== 'z' && key !== 'y') return;
        event.preventDefault();
        event.stopPropagation();
      };
      target.shell.addEventListener('keydown', attempt.blockHistoryKeys, true);
    }
    target.shell.setAttribute('data-dictation-state', recording ? 'recording' : 'finalizing');
    // The button shows the state: recording, or busy while the microphone is
    // prepared or the last words are checked.
    target.button.toggleAttribute('data-recording', recording);
    target.button.toggleAttribute('data-dictation-busy', !recording);
    target.button.setAttribute('aria-pressed', String(recording));
    if (target.kind === 'composer') target.refreshSendState?.();
  }

  private unlock(attempt: Attempt): void {
    const { target } = attempt;
    target.button.removeAttribute('data-recording');
    target.button.removeAttribute('data-dictation-busy');
    target.button.removeAttribute('aria-pressed');
    target.button.style.removeProperty('--dictation-progress');
    if (attempt.blockTyping) {
      this.typingSurface(target).removeEventListener('beforeinput', attempt.blockTyping, true);
      attempt.blockTyping = null;
    }
    if (attempt.blockHistoryKeys) {
      target.shell.removeEventListener('keydown', attempt.blockHistoryKeys, true);
      attempt.blockHistoryKeys = null;
    }
    if (!this.validTarget(attempt)) return;
    target.shell.removeAttribute('data-dictation-state');
    if (target.kind === 'composer') target.refreshSendState?.();
  }

  private clearRecordingTimers(attempt: Attempt): void {
    if (attempt.ceiling) { clearTimeout(attempt.ceiling); attempt.ceiling = null; }
    if (attempt.progress) { clearInterval(attempt.progress); attempt.progress = null; }
  }

  private clearFinalDeadline(attempt: Attempt): void {
    if (!attempt.session || attempt.session.finalDeadline === null) return;
    clearTimeout(attempt.session.finalDeadline);
    attempt.session.finalDeadline = null;
  }

  private observeInterruption(attempt: Attempt): void {
    attempt.capture!.interrupted.then((reason) => {
      if (this.current(attempt)
        && (this.state === 'acquiring-permission' || this.state === 'recording')) {
        this.cancel(attempt, 'Recording stopped. Edit the draft if needed.', true, reason);
      }
    });
  }

  /** Release the active slot before the first PCM while retaining the
   * permission promise’s first outcome for the original, still-current composer. */
  private releaseWhileAcquiring(attempt: Attempt): void {
    if (!this.current(attempt)) return;
    attempt.mic?.({ stage: 'cancelled', cause: 'tap' });
    attempt.terminal = true;
    attempt.releasedPending = true;
    attempt.acceptingPcm = false;
    attempt.removeListeners();
    this.unlock(attempt);
    this.setStatus(attempt.target, '');
    this.active = null;
    this.state = 'idle';
    if (attempt.capture) {
      void attempt.capture.cancel().catch(() => {}).then(() => {
        this.reportReleasedPermission(attempt, '');
      });
    } else {
      this.releasedOutcomes.add(attempt);
    }
  }

  private reportReleasedPermission(attempt: Attempt, status: string): void {
    this.releasedOutcomes.delete(attempt);
    if (!attempt.mayReportPermissionOutcome || this.disposed || this.active
      || !this.validTarget(attempt)) return;
    attempt.mayReportPermissionOutcome = false;
    this.setStatus(attempt.target, status);
  }

  private invalidateReleasedOutcomes(): void {
    for (const attempt of this.releasedOutcomes) attempt.mayReportPermissionOutcome = false;
    this.releasedOutcomes.clear();
  }

  private validTarget(attempt: Attempt): boolean {
    const { target } = attempt;
    if (target.kind === 'editor') return target.shell.isConnected;
    return target.shell.isConnected && target.input.isConnected
      && target.shell.getAttribute('data-session') === attempt.modelId;
  }

  private setStatus(target: DictationTarget, text: string): void {
    // A file is not a draft: the editor says the first sentence only.
    const said = target.kind === 'editor' ? text.replace(/ Edit the draft if needed\.$/, '') : text;
    if (target.status.isConnected) target.status.textContent = said;
  }

  private current(attempt: Attempt): boolean {
    return !this.disposed && this.active === attempt && !attempt.terminal;
  }
}

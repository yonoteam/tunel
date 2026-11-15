import { startPcmCapture, type CaptureSession } from './audio-capture.js';
import { DictationTransport, type DictationConn } from './dictation-transport.js';
import type { ConnEvent } from './conn.js';

export type DictationState = 'idle' | 'acquiring-permission' | 'recording' | 'finalizing';

export interface DictationTarget {
  shell: HTMLElement;
  input: HTMLTextAreaElement;
  button: HTMLButtonElement;
  status: HTMLElement;
  refreshSendState?: () => void;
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
  pointerId: number;
  /** Cancels typing while the microphone owns the draft; null when not locked. */
  blockTyping: ((event: Event) => void) | null;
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
}

interface ControllerOptions {
  conn: DictationConn;
  capture?: (onChunk: (bytes: Uint8Array) => void) => Promise<CaptureSession>;
  createTransport?: (options: { modelId: string; requestId: string; conn: DictationConn }) => TransportLike;
  requestId?: () => string;
  now?: () => number;
  visibilityDocument?: Document;
}

const CONTEXT_BYTES = 4_096;
const RECORDING_MS = 120_000;
export const DICTATION_MARKER = '[Phone dictation; transcription may be phonetic.]\n';
// The server owns a 30-second inference deadline. Leave enough room for its
// typed timeout to cross both links instead of racing it with an equal timer.
const FINAL_MS = 32_000;

function requestId(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, '0')).join('');
}

/** Keep the context nearest the insertion point without returning malformed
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
  private readonly capture: (onChunk: (bytes: Uint8Array) => void) => Promise<CaptureSession>;
  private readonly createTransport: NonNullable<ControllerOptions['createTransport']>;
  private readonly makeRequestId: () => string;
  private readonly now: () => number;
  private readonly visibilityDocument: Document;

  constructor(private readonly options: ControllerOptions) {
    this.capture = options.capture ?? ((onChunk) => startPcmCapture(onChunk));
    this.createTransport = options.createTransport
      ?? ((transportOptions) => new DictationTransport(transportOptions));
    this.makeRequestId = options.requestId ?? requestId;
    this.now = options.now ?? (() => Date.now());
    this.visibilityDocument = options.visibilityDocument ?? document;
  }

  /** Starts all gesture-sensitive microphone work before returning. */
  pointerDown(modelId: string, target: DictationTarget, event: PointerEvent): void {
    if (this.disposed || !event.isPrimary || event.button !== 0) return;
    event.preventDefault();
    if (this.active) {
      this.setStatus(target, 'Transcription is busy.');
      return;
    }
    this.invalidateReleasedOutcomes();
    try { target.button.setPointerCapture(event.pointerId); } catch { /* synthetic event or lost pointer */ }

    const attempt: Attempt = {
      generation: ++this.generation, modelId, requestId: this.makeRequestId(), target,
      pointerId: event.pointerId, blockTyping: null,
      capture: null, transport: null, session: null, chunks: [], firstPcm: false, acceptingPcm: true,
      finishStarted: false, captureCleanupStarted: false, terminal: false,
      releasedPending: false, mayReportPermissionOutcome: true,
      startedAt: 0, ceiling: null, progress: null,
      removeListeners: () => {},
    };
    this.active = attempt;
    this.state = 'acquiring-permission';
    target.button.setAttribute('aria-pressed', 'true');
    this.setStatus(target, 'Preparing microphone…');
    attempt.removeListeners = this.listen(attempt);

    // Do not move this call behind an await or a promise callback: iOS binds
    // AudioContext resume and getUserMedia permission to this pointer gesture.
    let starting: Promise<CaptureSession>;
    try {
      starting = this.capture((bytes) => this.onPcm(attempt, bytes));
    } catch (cause) {
      this.startFailed(attempt, cause);
      return;
    }
    void starting.then((capture) => {
      if (attempt.releasedPending) {
        void capture.cancel().catch(() => {}).then(() => {
          this.reportReleasedPermission(attempt, 'Microphone ready — hold to dictate.');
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
      this.applySpan(attempt, event.text);
      attempt.transport?.settle();
      if (this.state === 'recording') this.completeAfterCaptureCloses(attempt, '');
      else this.complete(attempt, '');
      return;
    }

    attempt.transport?.settle();
    let status: string;
    if (session.hasPartial) {
      // Once the operator has seen usable words, a contradictory terminal
      // failure must not erase them. Keep the draft and make the uncertainty
      // explicit instead.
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
    if (attempt) this.cancel(attempt, '', false);
  }

  dispose(): void {
    this.invalidateReleasedOutcomes();
    const attempt = this.active;
    if (attempt) this.cancel(attempt, '', false);
    this.disposed = true;
  }

  /** Used by the app render boundary to distinguish a refresh of the current
   * conversation from navigation to a different resident. */
  belongsTo(modelId: string | null): boolean {
    if (this.active !== null && this.active.modelId !== modelId) return false;
    // An early release deliberately frees `active`, but its first permission
    // outcome still owns the original ordinary composer until it settles. A
    // route check must see that ownership too, or opening the Spawned pane
    // leaves a hidden status node eligible for a late write.
    for (const attempt of this.releasedOutcomes) {
      if (attempt.mayReportPermissionOutcome && attempt.modelId !== modelId) return false;
    }
    return true;
  }

  private listen(attempt: Attempt): () => void {
    const { button } = attempt.target;
    const up = (event: Event) => {
      if ((event as PointerEvent).pointerId !== attempt.pointerId) return;
      attempt.removeListeners();
      if (this.state === 'acquiring-permission') this.releaseWhileAcquiring(attempt);
      else if (this.state === 'recording') this.finish(attempt);
    };
    const abandon = (event: Event) => {
      if ((event as PointerEvent).pointerId !== attempt.pointerId) return;
      attempt.removeListeners();
      this.cancel(attempt, 'Recording stopped. Edit the draft if needed.', true);
    };
    const hidden = () => {
      if (this.visibilityDocument.visibilityState === 'hidden') {
        attempt.removeListeners();
        this.cancel(attempt, 'Recording stopped. Edit the draft if needed.', true);
      }
    };
    button.addEventListener('pointerup', up);
    button.addEventListener('pointercancel', abandon);
    button.addEventListener('lostpointercapture', abandon);
    this.visibilityDocument.addEventListener('visibilitychange', hidden);
    let removed = false;
    return () => {
      if (removed) return;
      removed = true;
      button.removeEventListener('pointerup', up);
      button.removeEventListener('pointercancel', abandon);
      button.removeEventListener('lostpointercapture', abandon);
      this.visibilityDocument.removeEventListener('visibilitychange', hidden);
    };
  }

  private onPcm(attempt: Attempt, bytes: Uint8Array): void {
    if (!this.current(attempt) || !attempt.acceptingPcm) return;
    if (!attempt.session) {
      attempt.chunks.push(bytes.slice());
      attempt.firstPcm = true;
      this.maybeStartRecording(attempt);
      return;
    }
    try {
      attempt.transport!.append(bytes);
      attempt.session.uploadSeq += 1;
    } catch {
      this.cancel(attempt, attempt.session.hasPartial
        ? 'Final check failed. Edit the draft if needed.' : 'Recording stopped. Try again.', true);
    }
  }

  private maybeStartRecording(attempt: Attempt): void {
    if (!this.current(attempt) || !attempt.capture || !attempt.firstPcm || attempt.session) return;
    if (!this.validTarget(attempt)) { this.cancel(attempt, '', false); return; }
    const { input } = attempt.target;
    const start = input.selectionStart ?? input.value.length;
    const end = input.selectionEnd ?? start;
    const prefix = input.value.slice(0, start);
    const suffix = input.value.slice(end);
    const session: DictationSession = {
      modelId: attempt.modelId, requestId: attempt.requestId,
      selectionStart: start, selectionEnd: end, prefix, suffix,
      selectedOriginal: input.value.slice(start, end), latestSpan: '', latestRevision: -1,
      hasPartial: false, durationMs: 0, uploadSeq: 0, finalDeadline: null,
    };
    try {
      const transport = this.createTransport({
        modelId: attempt.modelId, requestId: attempt.requestId, conn: this.options.conn,
      });
      transport.begin(boundedContext(prefix, 'left'), boundedContext(suffix, 'right'));
      attempt.transport = transport;
      attempt.session = session;
      attempt.startedAt = this.now();
      this.state = 'recording';
      this.lock(attempt, true);
      this.setStatus(attempt.target, 'Listening…');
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
    } catch {
      void attempt.capture.cancel();
      void attempt.transport?.cancel();
      this.complete(attempt, 'Recording could not start.');
    }
  }

  private finish(attempt: Attempt): void {
    if (!this.current(attempt) || this.state !== 'recording' || attempt.finishStarted
      || !attempt.capture || !attempt.transport || !attempt.session) return;
    attempt.finishStarted = true;
    attempt.removeListeners();
    this.clearRecordingTimers(attempt);
    this.state = 'finalizing';
    this.lock(attempt, false);
    this.setStatus(attempt.target, 'Finishing…');
    void attempt.capture.stop().then(() => {
      if (!this.current(attempt) || this.state !== 'finalizing') return;
      // The worklet's stop acknowledgement comes only after its last buffered
      // PCM callback. Freeze transport appends here, not on pointer release.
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

  private cancel(attempt: Attempt, status: string, mayMutate: boolean): void {
    if (!this.current(attempt) || attempt.terminal) return;
    attempt.terminal = true;
    attempt.acceptingPcm = false;
    attempt.removeListeners();
    this.clearRecordingTimers(attempt);
    this.clearFinalDeadline(attempt);
    if (attempt.session) attempt.session.durationMs = Math.max(0, this.now() - attempt.startedAt);
    void attempt.capture?.cancel();
    void attempt.transport?.cancel();
    if (attempt.session && !attempt.session.hasPartial && mayMutate) this.restoreOriginal(attempt);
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
    this.unlock(attempt);
    if (this.validTarget(attempt)) {
      this.setStatus(attempt.target, status);
      attempt.target.input.focus({ preventScroll: true });
    }
    this.active = null;
    this.state = 'idle';
  }

  /** A server can reject an admitted request while the microphone is still
   * open. Do not expose the retry affordance until WebKit has actually closed
   * that capture: opening a second AudioContext during close can fail even
   * though a retry a moment later succeeds. */
  private completeAfterCaptureCloses(attempt: Attempt, status: string): void {
    if (!this.current(attempt) || attempt.captureCleanupStarted) return;
    attempt.captureCleanupStarted = true;
    attempt.acceptingPcm = false;
    attempt.removeListeners();
    this.clearRecordingTimers(attempt);
    this.clearFinalDeadline(attempt);
    this.state = 'finalizing';
    this.lock(attempt, false);
    this.setStatus(attempt.target, 'Finishing…');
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

  private applySpan(attempt: Attempt, span: string): void {
    const session = attempt.session;
    if (!session || !this.validTarget(attempt)) return;
    const { input } = attempt.target;
    const body = `${session.prefix}${span}${session.suffix}`;
    // Put provenance in the text the operator can see and edit, rather than
    // hiding metadata from one side of the conversation. The first partial
    // adds it, so a retained partial, navigation-restored draft, failed send,
    // or later dictation all carry the same honest marker without special
    // state. A second dictated span must not add it twice.
    const markerOffset = body.startsWith(DICTATION_MARKER) ? 0 : DICTATION_MARKER.length;
    input.value = markerOffset === 0 ? body : `${DICTATION_MARKER}${body}`;
    const caret = markerOffset + session.prefix.length + span.length;
    input.setSelectionRange(caret, caret);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  }

  private restoreOriginal(attempt: Attempt): void {
    const session = attempt.session;
    if (!session || !this.validTarget(attempt)) return;
    const { input } = attempt.target;
    const restored = `${session.prefix}${session.selectedOriginal}${session.suffix}`;
    const changed = input.value !== restored;
    input.value = restored;
    input.setSelectionRange(session.selectionStart, session.selectionEnd);
    if (changed) input.dispatchEvent(new Event('input', { bubbles: true }));
  }

  private lock(attempt: Attempt, recording: boolean): void {
    if (!this.validTarget(attempt)) return;
    // Assumption, not measured on a device: readOnly on the focused field may make
    // iOS dismiss the keyboard, and a refocus outside a gesture cannot raise it
    // again. Cancelling beforeinput blocks typing without touching the field.
    // IME composition events are not cancelable; applySpan overwrites whatever
    // composition leaves in the value.
    if (!attempt.blockTyping) {
      attempt.blockTyping = (event) => event.preventDefault();
      attempt.target.input.addEventListener('beforeinput', attempt.blockTyping, true);
    }
    attempt.target.shell.setAttribute('data-dictation-state', recording ? 'recording' : 'finalizing');
    attempt.target.button.toggleAttribute('data-recording', recording);
    attempt.target.button.setAttribute('aria-pressed', String(recording));
    attempt.target.refreshSendState?.();
  }

  private unlock(attempt: Attempt): void {
    const { target } = attempt;
    target.button.removeAttribute('data-recording');
    target.button.removeAttribute('aria-pressed');
    target.button.style.removeProperty('--dictation-progress');
    if (attempt.blockTyping) {
      target.input.removeEventListener('beforeinput', attempt.blockTyping, true);
      attempt.blockTyping = null;
    }
    if (!this.validTarget(attempt)) return;
    target.shell.removeAttribute('data-dictation-state');
    target.refreshSendState?.();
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
    attempt.capture!.interrupted.then(() => {
      if (this.current(attempt)
        && (this.state === 'acquiring-permission' || this.state === 'recording')) {
        this.cancel(attempt, 'Recording stopped. Edit the draft if needed.', true);
      }
    });
  }

  /** Releasing before the first PCM frees the global active slot immediately,
   * but remembers this one permission promise long enough to report its first
   * outcome on the original, still-current composer. */
  private releaseWhileAcquiring(attempt: Attempt): void {
    if (!this.current(attempt)) return;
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
        this.reportReleasedPermission(attempt, 'Microphone ready — hold to dictate.');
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
    return attempt.target.shell.isConnected && attempt.target.input.isConnected
      && attempt.target.shell.getAttribute('data-session') === attempt.modelId;
  }

  private setStatus(target: DictationTarget, text: string): void {
    if (target.status.isConnected) target.status.textContent = text;
  }

  private current(attempt: Attempt): boolean {
    return !this.disposed && this.active === attempt && !attempt.terminal;
  }
}

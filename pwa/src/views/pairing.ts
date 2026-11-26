// Pair by entering the phone's code at `sudo tunneld add-device`. Desk approval
// completes the request already sent by the phone. Fall back to pasting
// `tunneld pair` output when requested or when `/server-key` is unavailable on
// an older server.
//
// Code pairing requires the Home Screen app: pairing a Safari tab would not
// pair the installed app. Tabs show instructions without requesting pairing,
// but still offer the paste route. Inject network steps to test retry behavior
// without a server.

import { codeBox, el } from './parts.js';
import { DEVICE_NAME_MAX } from '../wire.js';
import type { PairedState } from '../store.js';
import { PairRefusedError } from '../conn.js';

/** The app supplies network and persistence dependencies. */
export interface PairingDeps {
  /** The server's Noise key from `/server-key`, or `'old-server'` when the
   *  route does not exist. Throws when the server could not be asked. */
  fetchServerKey(): Promise<string | 'old-server'>;
  /** One code request, pinned to `serverPubHex`. Settles when the computer
   *  approves, rejects on a refusal (`PairRefusedError`) or a lost socket.
   *  `onSent` is called once the request itself has gone to the server. */
  pairByCode(serverPubHex: string, code: string, onSent?: () => void): Promise<PairedState>;
  pairByPaste(input: string, name: string): Promise<PairedState>;
  /** Stores the pairing and enters the app. */
  onPaired(state: PairedState): Promise<void>;
  /** The screen's one code. Defaults to `randomCode`. */
  newCode?: () => string;
  /** Waits before the next try. Defaults to a timer. */
  pause?: (ms: number) => Promise<void>;
  /** Close the pending code request when switching to fallback or stopping,
   *  so the computer no longer retains it for approval. */
  abandon?: () => void;
  /** Whether this page runs as the app opened from the Home Screen. Defaults
   *  to `isStandalone`. */
  standalone?: () => boolean;
}

/** Support iOS's `navigator.standalone` as well as the display-mode query. */
export function isStandalone(): boolean {
  if ((navigator as Navigator & { standalone?: boolean }).standalone === true) return true;
  return typeof window.matchMedia === 'function' && window.matchMedia('(display-mode: standalone)').matches;
}

/** The pairing screen keeps detailed errors in the console rather than on either screen. */
const PAIRING = 'Pairing…';
const PAIRING_FAILED = 'Pairing failed. Try again.';

export interface PairingHandle {
  /** Ends the code loop and hangs up the request in flight. */
  stop(): void;
  /** Settles when the loop has stopped: paired, switched to the fallback, or
   *  stopped. */
  readonly settled: Promise<void>;
}

/** The random-code generator rejects draws above the largest multiple of a million within the 32-bit
 *  range to produce uniform six-digit codes, including leading zeros. */
export function randomCode(fill: (a: Uint32Array) => Uint32Array = (a) => crypto.getRandomValues(a)): string {
  const limit = Math.floor(0x1_0000_0000 / 1_000_000) * 1_000_000;
  const buf = new Uint32Array(1);
  for (;;) {
    const v = fill(buf)[0]!;
    if (v < limit) return String(v % 1_000_000).padStart(6, '0');
  }
}

export function formatCode(code: string): string {
  return `${code.slice(0, 3)} ${code.slice(3)}`;
}

/** Back off while the computer is not ready for pairing. The maximum bounds
 *  the retry delay once the computer reaches its pairing step. Double the
 *  delay between the first and maximum values. Units are ms. */
export const PAIR_RETRY_FIRST_MS = 1_000;
export const PAIR_RETRY_MAX_MS = 10_000;

export function retryDelay(failures: number): number {
  return Math.min(PAIR_RETRY_MAX_MS, PAIR_RETRY_FIRST_MS * 2 ** Math.max(0, failures - 1));
}

/** Expiry follows an approval wait. Other refusals occur on arrival. */
function refusedOnArrival(e: unknown): boolean {
  return e instanceof PairRefusedError && e.reason !== 'expired';
}

/** A `#pair=` fragment already contains desk output, so submit it immediately
 *  through the paste fallback. */
export function renderPairing(root: HTMLElement, deps: PairingDeps, opts: { fragment?: string } = {}): PairingHandle {
  const newCode = deps.newCode ?? randomCode;
  const pause = deps.pause ?? ((ms: number) => new Promise<void>((r) => setTimeout(r, ms)));
  let stopped = false;
  let resolveSettled!: () => void;
  const settled = new Promise<void>((r) => { resolveSettled = r; });

  const showFallback = () => {
    stopped = true;
    deps.abandon?.();
    drawFallback(root, deps, opts.fragment);
    resolveSettled();
  };

  if (opts.fragment !== undefined) {
    showFallback();
    return { stop() {}, settled };
  }

  // Do not pair a browser tab instead of the installed app.
  if (!(deps.standalone ?? isStandalone)()) {
    stopped = true;
    const other = el('button', { className: 'btn btn--sm pair-other' }, 'Paste from the computer instead') as HTMLButtonElement;
    other.type = 'button';
    other.dataset['pairFallback'] = '';
    other.addEventListener('click', () => drawFallback(root, deps));
    const screen = el('div', { className: 'pairing' });
    screen.dataset['pairing'] = 'home';
    screen.append(el('p', {}, 'Open Tunel from the Home Screen to pair.'), other);
    root.replaceChildren(screen);
    resolveSettled();
    return { stop() {}, settled };
  }

  // Reuse the code across retries. The server replaces matching requests,
  // while new codes consume submission limits and operator attempts.
  // Only a reload generates another code.
  const code = newCode();
  const shown = codeBox(formatCode(code));
  shown.dataset['pairCode'] = code;
  const other = el('button', { className: 'btn btn--sm pair-other' }, 'Paste from the computer instead') as HTMLButtonElement;
  other.type = 'button';
  other.dataset['pairFallback'] = '';
  other.addEventListener('click', showFallback);
  const status = el('p', { className: 'pair-status' });
  status.dataset['pairStatus'] = '';
  const screen = el('div', { className: 'pairing' });
  screen.dataset['pairing'] = 'code';
  screen.append(
    el('h2', {}, 'Pair this device.'),
    el('p', {}, 'Type this code on the computer:'),
    shown,
    other,
    status,
  );
  root.replaceChildren(screen);

  void (async () => {
    let failures = 0;
    while (!stopped) {
      let key: string | 'old-server';
      try {
        key = await deps.fetchServerKey();
      } catch {
        if (stopped) break;
        failures++;
        await pause(retryDelay(failures));
        continue;
      }
      if (stopped) break;
      if (key === 'old-server') { showFallback(); return; }
      let sent = false;
      let state: PairedState;
      try {
        state = await deps.pairByCode(key, code, () => { sent = true; });
      } catch (e) {
        if (stopped) break;
        // A sent request without an arrival refusal was waiting for approval.
        // Reset backoff to the first retry delay because the computer was ready.
        if (sent && !refusedOnArrival(e)) failures = 0;
        failures++;
        await pause(retryDelay(failures));
        continue;
      }
      if (stopped) break;
      status.textContent = PAIRING;
      try {
        await deps.onPaired(state);
        stopped = true;
        break;
      } catch (err) {
        // Persistence or app entry failed after pairing. Reusing the code
        // lets the server answer `paired` again.
        console.warn('pairing failed', err);
        status.textContent = PAIRING_FAILED;
        failures++;
        await pause(retryDelay(failures));
      }
    }
    resolveSettled();
  })();

  return { stop() { stopped = true; deps.abandon?.(); }, settled };
}

function drawFallback(root: HTMLElement, deps: PairingDeps, fragment?: string): void {
  const nameInput = el('input') as HTMLInputElement;
  nameInput.type = 'text';
  nameInput.autocomplete = 'off';
  nameInput.maxLength = DEVICE_NAME_MAX;
  nameInput.dataset['pairName'] = '';
  const nameField = el('label', { className: 'pair-field' });
  nameField.append(el('span', {}, 'Name this device'), nameInput);

  const text = el('textarea') as HTMLTextAreaElement;
  text.placeholder = 'Paste the text the computer printed.';
  text.rows = 4;
  text.dataset['pairText'] = '';
  const textField = el('label', { className: 'pair-field' });
  textField.append(el('span', {}, 'From the computer'), text);

  const pair = el('button', { className: 'btn btn--accent btn--wide' }, 'Pair') as HTMLButtonElement;
  pair.type = 'button';
  pair.dataset['pairSubmit'] = '';
  const status = el('p', { className: 'pair-status' });
  status.dataset['pairStatus'] = '';

  const screen = el('div', { className: 'pairing' });
  screen.dataset['pairing'] = 'paste';
  screen.append(nameField, textField, pair, status);
  root.replaceChildren(screen);

  const submit = async (input: string, name: string) => {
    try {
      status.textContent = PAIRING;
      const state = await deps.pairByPaste(input, name);
      await deps.onPaired(state);
    } catch (err) {
      console.warn('pairing failed', err);
      status.textContent = PAIRING_FAILED;
    }
  };
  pair.addEventListener('click', () => {
    const name = nameInput.value.trim();
    if (!name) { status.textContent = 'Enter a name.'; return; }
    void submit(text.value, name);
  });
  // Pair links supply desk output but no device name.
  if (fragment !== undefined) void submit(fragment, PAIR_LINK_NAME);
}

/** Pair links submit automatically without a typed device name. */
export const PAIR_LINK_NAME = 'Device';

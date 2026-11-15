// The app's first screen on a device that has never paired.
//
// Two screens, and the first is the ordinary one. "Pair this device" shows a
// six-digit code, and the operator types it into `sudo tunneld add-device` at
// the computer. The phone has already sent its request, so the computer's
// approval is what pairs it. The second screen, reached by "Paste from the
// computer instead" (or straight away from a server too old to answer
// `/server-key`), takes the text `tunneld pair` printed and a name.
//
// The code screen runs only in the app opened from the Home Screen. In a
// Safari tab it would pair the tab, which is not the app the operator keeps,
// so a tab shows one line saying where to open it instead and asks nothing.
// The paste route stays reachable from there.
//
// Every network step is a dependency, so the screen can be driven without a
// server and the retry rules read in one place.

import { codeBox, el } from './parts.js';
import { DEVICE_NAME_MAX } from '../wire.js';
import type { PairedState } from '../store.js';
import { PairRefusedError } from '../conn.js';

/** What the screen asks of the world. `app.ts` supplies the real ones. */
export interface PairingDeps {
  /** The server's Noise key from `/server-key`, or `'old-server'` when the
   *  route does not exist. Throws when the server could not be asked. */
  fetchServerKey(): Promise<string | 'old-server'>;
  /** One code request, pinned to `serverPubHex`. Settles when the computer
   *  approves, rejects on a refusal (`PairRefusedError`) or a lost socket.
   *  `onSent` is called once the request itself has gone to the server. */
  pairByCode(serverPubHex: string, code: string, onSent?: () => void): Promise<PairedState>;
  /** The paste flow: the computer's printed text and the typed name. */
  pairByPaste(input: string, name: string): Promise<PairedState>;
  /** Stores the pairing and enters the app. */
  onPaired(state: PairedState): Promise<void>;
  /** The screen's one code. Defaults to `randomCode`. */
  newCode?: () => string;
  /** Waits before the next try. Defaults to a timer. */
  pause?: (ms: number) => Promise<void>;
  /** Hangs up the code request in flight, so the computer stops holding it.
   *  Called when the operator leaves for the fallback or the screen stops. */
  abandon?: () => void;
  /** Whether this page runs as the app opened from the Home Screen. Defaults
   *  to `isStandalone`. */
  standalone?: () => boolean;
}

/** The app opened from the Home Screen, not a browser tab: the
 *  `display-mode: standalone` media query, or iOS's own `navigator.standalone`
 *  for engines that do not answer the query. */
export function isStandalone(): boolean {
  if ((navigator as Navigator & { standalone?: boolean }).standalone === true) return true;
  return typeof window.matchMedia === 'function' && window.matchMedia('(display-mode: standalone)').matches;
}

/** P3, the status line on both pairing screens. What went wrong in detail
 *  goes to the console, never to the screen. */
const PAIRING = 'Pairing…';
const PAIRING_FAILED = 'Pairing failed. Try again.';

export interface PairingHandle {
  /** Ends the code loop and hangs up the request in flight. */
  stop(): void;
  /** Settles when the loop has stopped: paired, switched to the fallback, or
   *  stopped. */
  readonly settled: Promise<void>;
}

/** Six decimal digits from `crypto.getRandomValues`, uniform over 000000 to
 *  999999. A 32-bit draw at or above the largest multiple of a million is
 *  drawn again, so no code is likelier than another. */
export function randomCode(fill: (a: Uint32Array) => Uint32Array = (a) => crypto.getRandomValues(a)): string {
  const limit = Math.floor(0x1_0000_0000 / 1_000_000) * 1_000_000;
  const buf = new Uint32Array(1);
  for (;;) {
    const v = fill(buf)[0]!;
    if (v < limit) return String(v % 1_000_000).padStart(6, '0');
  }
}

/** "482913" drawn as "482 913", so it reads in two halves. */
export function formatCode(code: string): string {
  return `${code.slice(0, 3)} ${code.slice(3)}`;
}

/** The first wait after a failed try, and the longest. Doubling between
 *  them keeps a phone that opened before the computer reached its pairing
 *  step from asking many times a second, and the ceiling bounds how long the
 *  computer waits for the request once it gets there. */
export const PAIR_RETRY_FIRST_MS = 1_000;
export const PAIR_RETRY_MAX_MS = 10_000;

/** The wait before try `n + 1`, after `n` failures in a row. */
export function retryDelay(failures: number): number {
  return Math.min(PAIR_RETRY_MAX_MS, PAIR_RETRY_FIRST_MS * 2 ** Math.max(0, failures - 1));
}

/** The refusals the server gives as a request arrives, before it waits. */
function refusedOnArrival(e: unknown): boolean {
  return e instanceof PairRefusedError && e.reason !== 'expired';
}

/** Draws the pairing screen into `root` and starts asking.
 *
 *  `fragment` is a `#pair=` link. It pairs at once by the paste route, on the
 *  fallback screen, because the link carries the computer's text already. */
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

  // P0: a browser tab sends no pairing request at all.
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

  // One code for the life of this screen. Every retry submits it again: the
  // server replaces a resubmitted request with the same keys and code, while
  // a new code would spend the session's submissions and the operator's
  // tries. Only a reload draws another.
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
        // A request the server held, rather than turned away as it arrived,
        // was waiting for the operator: the computer was at its pairing
        // step, so the next try goes at once and the wait starts again.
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
        // Paired, but storing it or opening the app failed. The same code
        // asked again is answered `paired` by the server, so try again.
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

/** The fallback: a name, then the computer's printed text, then Pair. */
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
  // A `#pair=` link has the computer's text already, and no name of its own.
  if (fragment !== undefined) void submit(fragment, PAIR_LINK_NAME);
}

/** The name a `#pair=` link pairs under. The link carries the computer's
 *  text and nothing typed, and the device opens it without a tap. */
export const PAIR_LINK_NAME = 'Device';

// @vitest-environment jsdom
// The pairing screens: the code screen a never-paired device opens on, and
// the paste fallback. The network is a set of stubs, so these tests decide
// what the screen draws and what it asks, never whether a server answers.
import { test, expect, vi } from 'vitest';
import {
  renderPairing, isStandalone, randomCode, formatCode, retryDelay, PAIR_LINK_NAME, PAIR_RETRY_MAX_MS,
  type PairingDeps,
} from '../src/views/pairing.js';
import { PairRefusedError } from '../src/conn.js';
import type { PairedState } from '../src/store.js';

const KEY = 'ab'.repeat(32);
const PAIRED: PairedState = { serverPubHex: KEY, deviceId: 'dev-1', wsUrl: 'wss://h/ws' };

/** A promise the test settles by hand. */
function later<T>() {
  let resolve!: (v: T) => void; let reject!: (e: unknown) => void;
  const promise = new Promise<T>((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject };
}

/** Lets every queued promise reaction run. */
async function settle(): Promise<void> {
  for (let i = 0; i < 20; i++) await Promise.resolve();
}

/** Stubs that record each code request and leave it for the test to answer. */
function harness(over: Partial<PairingDeps> = {}) {
  const asks: { key: string; code: string; sent: () => void; answer: ReturnType<typeof later<PairedState>> }[] = [];
  const pauses: number[] = [];
  const codes = ['482913', '105377', '990001', '000042'];
  let next = 0;
  const deps: PairingDeps = {
    fetchServerKey: vi.fn(async () => KEY),
    pairByCode: vi.fn((key: string, code: string, onSent?: () => void) => {
      const answer = later<PairedState>();
      asks.push({ key, code, sent: () => onSent?.(), answer });
      return answer.promise;
    }),
    pairByPaste: vi.fn(async () => PAIRED),
    onPaired: vi.fn(async () => {}),
    newCode: () => codes[next++ % codes.length]!,
    pause: async (ms: number) => { pauses.push(ms); },
    abandon: vi.fn(),
    standalone: () => true,
    ...over,
  };
  const root = document.createElement('div');
  return { root, deps, asks, pauses };
}

const text = (root: HTMLElement) => root.textContent ?? '';

test('a code is six digits drawn from crypto.getRandomValues, with no digit favoured', () => {
  const spy = vi.spyOn(crypto, 'getRandomValues');
  expect(randomCode()).toMatch(/^\d{6}$/);
  expect(spy).toHaveBeenCalled();
  spy.mockRestore();
  // A draw at or above the largest multiple of a million is drawn again.
  const limit = Math.floor(2 ** 32 / 1e6) * 1e6;
  const draws = [limit, 2 ** 32 - 1, 482913, 7];
  const fill = (a: Uint32Array) => { a[0] = draws.shift()!; return a; };
  expect(randomCode(fill)).toBe('482913');
  expect(randomCode(fill)).toBe('000007');
});

test('a code reads in two halves', () => {
  expect(formatCode('482913')).toBe('482 913');
});

test('the first screen shows the code and asks with the fetched key', async () => {
  const { root, deps, asks } = harness();
  renderPairing(root, deps);
  await settle();
  expect(text(root)).toContain('Pair this device.');
  expect(text(root)).toContain('Type this code on the computer:');
  expect(root.querySelector('[data-pair-code]')!.textContent).toBe('482 913');
  expect(root.querySelector('[data-pair-fallback]')!.textContent).toBe('Paste from the computer instead');
  expect(asks).toHaveLength(1);
  expect(asks[0]).toMatchObject({ key: KEY, code: '482913' });
});

test('an approval stores the pairing and enters the app', async () => {
  const { root, deps, asks } = harness();
  const h = renderPairing(root, deps);
  await settle();
  asks[0]!.answer.resolve(PAIRED);
  await h.settled;
  expect(deps.onPaired).toHaveBeenCalledWith(PAIRED);
  expect(deps.pairByCode).toHaveBeenCalledTimes(1);
});

test.each(['busy', 'limit', 'expired', 'wrong_peer', 'no_session'])('a %s refusal asks again with the same code', async (word) => {
  const { root, deps, asks } = harness();
  renderPairing(root, deps);
  await settle();
  asks[0]!.answer.reject(new PairRefusedError(word));
  await settle();
  expect(asks.map((a) => a.code)).toEqual(['482913', '482913']);
  expect(root.querySelector('[data-pair-code]')!.textContent).toBe('482 913');
});

test('a dropped socket asks again with the same code', async () => {
  const { root, deps, asks } = harness();
  renderPairing(root, deps);
  await settle();
  asks[0]!.answer.reject(new Error('closed during pairing'));
  await settle();
  expect(asks.map((a) => a.code)).toEqual(['482913', '482913']);
});

test('one code for the life of the screen, through every kind of failure', async () => {
  const { root, deps, asks, pauses } = harness();
  renderPairing(root, deps);
  const failures = [new PairRefusedError('no_session'), new PairRefusedError('busy'), new Error('closed during pairing'),
    new Error('server key mismatch'), new PairRefusedError('expired'), new PairRefusedError('no_session')];
  for (const [i, e] of failures.entries()) {
    await settle();
    asks[i]!.answer.reject(e);
  }
  await settle();
  expect(new Set(asks.map((a) => a.code))).toEqual(new Set(['482913']));
  expect(pauses).toEqual([1000, 2000, 4000, 8000, 10000, 10000]);
  expect(root.querySelector('[data-pair-code]')!.textContent).toBe('482 913');
});

test('a request the server held resets the wait', async () => {
  const { root, deps, asks, pauses } = harness();
  renderPairing(root, deps);
  for (let i = 0; i < 3; i++) {
    await settle();
    asks[i]!.sent();
    asks[i]!.answer.reject(new PairRefusedError('no_session'));
  }
  await settle();
  // Held, then lost: the computer was at its pairing step.
  asks[3]!.sent();
  asks[3]!.answer.reject(new Error('closed during pairing'));
  await settle();
  asks[4]!.answer.reject(new PairRefusedError('no_session'));
  await settle();
  expect(pauses).toEqual([1000, 2000, 4000, 1000, 2000]);
});

test('a pairing the app could not store says so and asks again', async () => {
  const diagnostic = vi.spyOn(console, 'warn').mockImplementation(() => {});
  try {
    const failure = new Error('storage is full');
    const onPaired = vi.fn<(s: PairedState) => Promise<void>>()
      .mockRejectedValueOnce(failure)
      .mockResolvedValueOnce(undefined);
    const { root, deps, asks } = harness({ onPaired });
    const h = renderPairing(root, deps);
    await settle();
    asks[0]!.answer.resolve(PAIRED);
    await settle();
    // P3, with nothing technical on the phone.
    expect(root.querySelector('[data-pair-status]')!.textContent).toBe('Pairing failed. Try again.');
    expect(text(root)).not.toContain('storage is full');
    expect(asks).toHaveLength(2);
    expect(asks[1]!.code).toBe('482913');
    asks[1]!.answer.resolve(PAIRED);
    await h.settled;
    expect(onPaired).toHaveBeenCalledTimes(2);
    expect(diagnostic.mock.calls).toEqual([['pairing failed', failure]]);
  } finally {
    diagnostic.mockRestore();
  }
});

// P3 on the code screen: once the computer approves, Pairing… while the app
// stores the pairing and opens. Mutation: drop that line; the status is empty.
test('an approval says Pairing… while the app opens', async () => {
  const entered = later<void>();
  const { root, deps, asks } = harness({ onPaired: vi.fn(() => entered.promise) });
  renderPairing(root, deps);
  await settle();
  expect(root.querySelector('[data-pair-status]')!.textContent).toBe('');
  asks[0]!.answer.resolve(PAIRED);
  await settle();
  expect(root.querySelector('[data-pair-status]')!.textContent).toBe('Pairing…');
  entered.resolve();
});

test('the wait grows and stops growing', () => {
  expect([1, 2, 3, 4, 5, 9].map(retryDelay)).toEqual([1000, 2000, 4000, 8000, 10000, 10000]);
});

test('a key the server could not be asked for is asked for again', async () => {
  let calls = 0;
  const { root, deps, asks, pauses } = harness({
    fetchServerKey: vi.fn(async () => { if (++calls < 3) throw new Error('offline'); return KEY; }),
  });
  renderPairing(root, deps);
  await settle();
  expect(pauses).toEqual([1000, 2000]);
  expect(asks).toHaveLength(1);
});

test('a server without /server-key shows the paste screen at once', async () => {
  const { root, deps } = harness({ fetchServerKey: vi.fn(async () => 'old-server' as const) });
  const h = renderPairing(root, deps);
  await h.settled;
  expect(root.querySelector('[data-pairing="paste"]')).not.toBeNull();
  expect(root.querySelector('[data-pair-code]')).toBeNull();
  expect(deps.pairByCode).not.toHaveBeenCalled();
});

test('the paste screen: a name first, then the computer text, then Pair', async () => {
  const { root, deps, asks } = harness();
  const h = renderPairing(root, deps);
  await settle();
  (root.querySelector('[data-pair-fallback]') as HTMLButtonElement).click();
  await h.settled;
  expect(deps.abandon).toHaveBeenCalled();
  // The code request in flight is abandoned, and its late answer changes nothing.
  asks[0]!.answer.resolve(PAIRED);
  await settle();
  expect(deps.onPaired).not.toHaveBeenCalled();

  const screen = root.querySelector('[data-pairing="paste"]')!;
  const fields = [...screen.querySelectorAll('input, textarea, button')];
  expect(fields.map((f) => f.tagName)).toEqual(['INPUT', 'TEXTAREA', 'BUTTON']);
  const labels = [...screen.querySelectorAll('label')].map((l) => l.querySelector('span')!.textContent);
  expect(labels).toEqual(['Name this device', 'From the computer']);
  const name = fields[0] as HTMLInputElement;
  const pasted = fields[1] as HTMLTextAreaElement;
  expect(name.value).toBe('');
  expect(pasted.placeholder).toBe('Paste the text the computer printed.');
  expect(pasted.rows).toBeGreaterThanOrEqual(3);
  expect(fields[2]!.textContent).toBe('Pair');
});

test('an empty name is refused and nothing is sent', async () => {
  const { root, deps } = harness({ fetchServerKey: vi.fn(async () => 'old-server' as const) });
  await renderPairing(root, deps).settled;
  (root.querySelector('[data-pair-text]') as HTMLTextAreaElement).value = '{"token":"t"}';
  (root.querySelector('[data-pair-name]') as HTMLInputElement).value = '   ';
  (root.querySelector('[data-pair-submit]') as HTMLButtonElement).click();
  await settle();
  expect(root.querySelector('[data-pair-status]')!.textContent).toBe('Enter a name.');
  expect(deps.pairByPaste).not.toHaveBeenCalled();
});

test('the typed name is what the pairing carries', async () => {
  const { root, deps } = harness({ fetchServerKey: vi.fn(async () => 'old-server' as const) });
  await renderPairing(root, deps).settled;
  (root.querySelector('[data-pair-text]') as HTMLTextAreaElement).value = '{"token":"t"}';
  (root.querySelector('[data-pair-name]') as HTMLInputElement).value = ' iPad ';
  (root.querySelector('[data-pair-submit]') as HTMLButtonElement).click();
  await settle();
  expect(deps.pairByPaste).toHaveBeenCalledWith('{"token":"t"}', 'iPad');
  expect(deps.onPaired).toHaveBeenCalledWith(PAIRED);
});

// P0. Mutation: drop the standalone check; a code request goes out from the
// tab and the code screen is drawn.
test('a Safari tab shows P0 and sends nothing, and the paste route stays reachable', async () => {
  const { root, deps } = harness({ standalone: () => false });
  await renderPairing(root, deps).settled;
  await settle();
  expect(root.querySelector('[data-pairing="home"]')!.textContent)
    .toContain('Open Tunel from the Home Screen to pair.');
  expect(root.querySelector('[data-pair-code]')).toBeNull();
  expect(deps.fetchServerKey).not.toHaveBeenCalled();
  expect(deps.pairByCode).not.toHaveBeenCalled();
  (root.querySelector('[data-pair-fallback]') as HTMLButtonElement).click();
  expect(root.querySelector('[data-pairing="paste"]')).not.toBeNull();
});

test('the Home Screen app runs the code loop', async () => {
  const { root, deps, asks } = harness({ standalone: () => true });
  renderPairing(root, deps);
  await settle();
  expect(root.querySelector('[data-pairing="code"]')).not.toBeNull();
  expect(asks).toHaveLength(1);
});

// The default reads the platform: the media query, or iOS's own flag.
test('isStandalone reads display-mode and navigator.standalone', () => {
  const nav = navigator as Navigator & { standalone?: boolean };
  const mm = window.matchMedia;
  try {
    window.matchMedia = ((q: string) => ({ matches: q === '(display-mode: standalone)' })) as never;
    expect(isStandalone()).toBe(true);
    window.matchMedia = (() => ({ matches: false })) as never;
    expect(isStandalone()).toBe(false);
    Object.defineProperty(nav, 'standalone', { value: true, configurable: true });
    expect(isStandalone()).toBe(true);
  } finally {
    window.matchMedia = mm;
    delete nav.standalone;
  }
});

// P3 on the paste screen. Mutation: put the error's message back in the
// status; the second assertion fails.
test('the paste screen says Pairing… and then Pairing failed. Try again., and nothing technical', async () => {
  const diagnostic = vi.spyOn(console, 'warn').mockImplementation(() => {});
  try {
    const answer = later<PairedState>();
    const { root, deps } = harness({
      fetchServerKey: vi.fn(async () => 'old-server' as const),
      pairByPaste: vi.fn(() => answer.promise),
    });
    await renderPairing(root, deps).settled;
    (root.querySelector('[data-pair-name]') as HTMLInputElement).value = 'iPad';
    (root.querySelector('[data-pair-submit]') as HTMLButtonElement).click();
    await settle();
    const status = root.querySelector('[data-pair-status]')!;
    expect(status.textContent).toBe('Pairing…');
    const failure = new Error('the pairing text is not JSON');
    answer.reject(failure);
    await settle();
    expect(status.textContent).toBe('Pairing failed. Try again.');
    expect(diagnostic.mock.calls).toEqual([['pairing failed', failure]]);
  } finally {
    diagnostic.mockRestore();
  }
});

test('a #pair= link pairs under the name Device', () => {
  expect(PAIR_LINK_NAME).toBe('Device');
});

test('a #pair= link pairs at once by the paste route', async () => {
  const { root, deps } = harness();
  await renderPairing(root, deps, { fragment: '#pair=abc' }).settled;
  await settle();
  expect(deps.fetchServerKey).not.toHaveBeenCalled();
  expect(deps.pairByPaste).toHaveBeenCalledWith('#pair=abc', PAIR_LINK_NAME);
});

// @vitest-environment jsdom
//
// Direct `run()` tests import app.ts, which starts its real bootstrap as a
// module side effect. That bootstrap must be observable so a test can let the
// IndexedDB read finish before jsdom tears its globals down.
import { afterEach, expect, test, vi } from 'vitest';

const control = vi.hoisted(() => {
  let releaseState: (() => void) | undefined;
  const loadPairedState = vi.fn(() => new Promise<null>((resolve) => {
    releaseState = () => resolve(null);
  }));
  return {
    loadPairedState,
    releaseState: () => releaseState?.(),
  };
});

vi.mock('../src/store.js', () => ({
  loadPairedState: control.loadPairedState,
  savePairedState: vi.fn(),
  parseBundle: vi.fn(),
  DEFAULT_DISPLAY_PREFS: { formatMessages: true, thinkingAnimation: true },
}));

vi.mock('../src/env.js', () => ({
  assertCrypto: vi.fn(),
  CryptoUnsupportedError: class CryptoUnsupportedError extends Error {},
}));

vi.mock('../src/identity.js', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../src/identity.js')>();
  return { ...actual, loadOrCreateDeviceKeys: async () => actual.generateDeviceKeys() };
});

afterEach(() => { vi.unstubAllGlobals(); });

test('initial startup stays awaitable until the paired-state read renders pairing', async () => {
  document.body.innerHTML = '<div id="app"></div>';
  // The pairing screen asks for the server key at once. Nothing answers here,
  // so the screen stays as first drawn.
  vi.stubGlobal('fetch', () => new Promise(() => {}));
  // Opened from the Home Screen, where the code screen runs (a tab draws P0).
  Object.defineProperty(navigator, 'standalone', { value: true, configurable: true });
  const { initialStartup } = await import('../src/app.js');

  expect(initialStartup).toBeInstanceOf(Promise);
  await vi.waitFor(() => expect(control.loadPairedState).toHaveBeenCalledTimes(1));

  let settled = false;
  void initialStartup.then(() => { settled = true; });
  await Promise.resolve();
  expect(settled).toBe(false);

  control.releaseState();
  await initialStartup;
  expect(document.querySelector('#app [data-pairing="code"]')?.textContent).toContain('Pair this device.');
});

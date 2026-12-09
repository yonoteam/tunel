import { expect } from 'vitest';
import { positionHistoryRows } from '../helpers/history-geometry.js';
import type { Phone } from './phone.js';

export const keys = (phone: Phone) => phone.all('[data-tail] > [data-history-row]')
  .map((row) => row.getAttribute('data-history-row')!);
export const start = (phone: Phone) => phone.$('[data-history-status]')?.textContent === 'Start of available history.';

export function assertOrdered(phone: Phone): void {
  const visible = keys(phone);
  expect(new Set(visible).size).toBe(visible.length);
  const sequences = visible.map((key) => Number(key.split(':')[0]));
  expect(sequences).toEqual([...sequences].sort((a, b) => a - b));
  expect(visible.length).toBeLessThanOrEqual(300);
}

export function demand(phone: Phone, repeats = 1): void {
  const tail = phone.$('[data-tail]') as HTMLElement;
  Object.defineProperties(tail, {
    clientHeight: { value: 200, configurable: true },
    scrollHeight: { value: 2_000, configurable: true },
  });
  const scroll = (top: number) => {
    tail.scrollTop = top;
    tail.dispatchEvent(new Event('scroll'));
  };
  positionHistoryRows(tail);
  scroll(300);
  for (let i = repeats - 1; i >= 0; i--) scroll(i);
}

export async function added(phone: Phone, before: readonly string[]): Promise<number> {
  await phone.until('visible history advances', () => keys(phone)[0] !== before[0] || start(phone), 30_000);
  assertOrdered(phone);
  return keys(phone).filter((key) => !before.includes(key)).length;
}


export async function openAtNewest(phone: Phone, modelId: string, newest: string): Promise<void> {
  await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 15_000);
  phone.openResident(modelId);
  await phone.until('the opening tail has arrived whole', () => {
    let done = false;
    phone.asThisDevice((conn) => { done = conn.historyBounds(`trace/${modelId}`) !== undefined; });
    return done && phone.screen().includes(newest);
  }, 30_000);
}

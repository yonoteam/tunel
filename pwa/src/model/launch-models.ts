/** The order of the model wheel at launch, and the row it opens on. Pure: the
 *  wheel view draws what this returns and decides nothing about order. */

import type { LaunchModelsAnswer } from '../wire.js';
import type { LaunchModelsView, LaunchRow } from '../views/types.js';
import { refusalReason } from './refusals.js';

/** One row of the wheel. `place` is set for Ollama's models only. */
export interface WheelEntry {
  id: string;
  label: string;
  place?: 'local' | 'cloud';
}

/** The offered models used recently first, in the order given (newest first),
 *  then the rest by `label`, compared with plain `<` so the order is the same
 *  on every engine and locale, ties broken by `id`. A recent id that is no
 *  longer offered is left out, and so is a repeat of one already placed. */
export function orderWheel(
  models: readonly WheelEntry[],
  recent: readonly string[],
): { rows: WheelEntry[]; recentCount: number } {
  const byId = new Map(models.map((m) => [m.id, m]));
  const first: WheelEntry[] = [];
  const placed = new Set<string>();
  for (const id of recent) {
    const m = byId.get(id);
    if (m && !placed.has(id)) {
      first.push(m);
      placed.add(id);
    }
  }
  const rest = models
    .filter((m) => !placed.has(m.id))
    .sort((a, b) => cmp(a.label, b.label) || cmp(a.id, b.id));
  return { rows: [...first, ...rest], recentCount: first.length };
}

function cmp(a: string, b: string): number {
  return a < b ? -1 : a > b ? 1 : 0;
}

/** The row the wheel opens on: the newest recent model still offered, else
 *  `fallback` (the harness default) if it is offered, else the first row. */
export function openingId(
  rows: readonly WheelEntry[],
  recent: readonly string[],
  fallback?: string,
): string | undefined {
  const offered = new Set(rows.map((r) => r.id));
  const newest = recent.find((id) => offered.has(id));
  if (newest !== undefined) return newest;
  if (fallback !== undefined && offered.has(fallback)) return fallback;
  return rows[0]?.id;
}

/** The launch wheel's model list: the ask in flight, if one is, and what is
 *  shown for the row it asked about. `nonce` is `null` once that ask has
 *  settled, or when it could not be sent at all. */
export interface LaunchModelsAsk {
  readonly nonce: string | null;
  readonly view: LaunchModelsView;
}

/** A row chosen: its ask replaces any earlier one, whose outcome is then
 *  never shown. With no link to ask on (`nonce` null), the list reads as the
 *  silence it would have become. */
export function launchModelsAsked(row: LaunchRow, nonce: string | null): LaunchModelsAsk {
  return { nonce, view: nonce === null ? { row, state: 'unreachable' } : { row, state: 'asking' } };
}

/** An answer, silence or refusal settles the list only when it is for the
 *  newest ask; for any other it hands `ask` back unchanged. */
export function launchModelsSettled(
  ask: LaunchModelsAsk | null,
  settled:
    | { kind: 'launch-models'; nonce: string; answer: LaunchModelsAnswer }
    | { kind: 'launch-models-unanswered'; nonce: string }
    | { kind: 'launch-models-refused'; nonce: string; because: string },
): LaunchModelsAsk | null {
  if (ask === null || ask.nonce !== settled.nonce) return ask;
  return { nonce: null, view: launchModelsView(ask.view.row, settled) };
}

/** What the launch wheel shows for `row` once its ask is settled: the answer,
 *  a silence, or a refusal. A refusal reads in the sentence the landing uses
 *  for its reason; a reason this app has no sentence for reads as a silence,
 *  which is what the deadline would have made of it anyway. */
export function launchModelsView(
  row: LaunchRow,
  settled:
    | { kind: 'launch-models'; answer: LaunchModelsAnswer }
    | { kind: 'launch-models-unanswered' }
    | { kind: 'launch-models-refused'; because: string },
): LaunchModelsView {
  if (settled.kind === 'launch-models') {
    const a = settled.answer;
    if (a.unreachable) return { row, state: 'unreachable' };
    return {
      row, state: 'models', models: a.models, recent: a.recent,
      ...(a.default !== undefined ? { default: a.default } : {}),
    };
  }
  if (settled.kind === 'launch-models-refused') {
    const sentence = refusalReason(settled.because);
    if (sentence !== undefined) return { row, state: 'refused', sentence };
  }
  return { row, state: 'unreachable' };
}

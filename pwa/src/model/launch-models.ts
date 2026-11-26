/** Compute wheel order and opening selection here. The view displays
 * these choices without applying its own ordering policy. */

import type { LaunchModelsAnswer } from '../wire.js';
import type { LaunchModelsView, LaunchRow } from '../views/types.js';
import { refusalReason } from './refusals.js';

/** Only Ollama models supply `place`. */
export interface WheelEntry {
  id: string;
  label: string;
  place?: 'local' | 'cloud';
}

/** The wheel order places offered recents first in their supplied newest-first order,
 * omitting stale and duplicate recent ids. Sort other models by label
 * and then id with plain `<` comparisons for engine- and locale-independent
 * order. */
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

/** The opening selection prefers the newest offered recent, then the offered harness default,
 * then the first row. */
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

/** The request retains its nonce until settlement. Null also represents an
 * unsent request. */
export interface LaunchModelsAsk {
  readonly nonce: string | null;
  readonly view: LaunchModelsView;
}

/** A new row supersedes the previous request so its answer cannot
 * update the current wheel. An unsent request displays `unreachable`. */
export function launchModelsAsked(row: LaunchRow, nonce: string | null): LaunchModelsAsk {
  return { nonce, view: nonce === null ? { row, state: 'unreachable' } : { row, state: 'asking' } };
}

/** The transition preserves object identity for outcomes that do not match the newest
 * request. */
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

/** The view state uses the landing’s refusal sentence when available. An unknown
 * refusal reason displays `unreachable`, like an unanswered request. */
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

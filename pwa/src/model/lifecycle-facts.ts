/** Lifecycle vocabulary and independent facts used by presentation policies. */
export type ExecutionKind = 'independent' | 'native';

export const KNOWN_INDEPENDENT_STATES: readonly string[] = ['starting', 'running', 'handing-off', 'handed-off', 'stopped', 'reconfiguring', 'unreachable'];
export const KNOWN_NATIVE_STATES: readonly string[] = ['discovered', 'running', 'cancelling', 'completed', 'cancelled', 'failed', 'unknown', 'detached'];
const knownIndependent = new Set(KNOWN_INDEPENDENT_STATES);
const knownNative = new Set(KNOWN_NATIVE_STATES);

export function isKnownLifecycleWord(kind: ExecutionKind, word: string): boolean {
  return (kind === 'native' ? knownNative : knownIndependent).has(word);
}

const possiblyAlive = new Set(['running', 'starting', 'handing-off', 'reconfiguring', 'unreachable']);
const decisionReachable = new Set(['running', 'starting']);
const spawnedIndependentActive = new Set(['starting', 'running', 'handing-off']);
const spawnedIndependentInactive = new Set(['stopped', 'handed-off']);
const spawnedNativeActive = new Set(['discovered', 'running', 'cancelling']);
const spawnedNativeInactive = new Set(['completed', 'cancelled', 'failed', 'detached']);
const measuredNativeActive = new Set(['discovered', 'running']);
const retirementNativeTerminal = new Set(['completed', 'cancelled', 'failed', 'detached']);
const closureIndependentActive = new Set(['starting', 'running', 'handing-off', 'reconfiguring']);
const closureNativeActive = new Set(['discovered', 'running', 'cancelling']);
const closureNativeTerminal = new Set(['completed', 'cancelled', 'failed', 'detached']);
const removalNativeTerminal = new Set(['completed', 'cancelled', 'failed', 'detached']);

export function independentPossiblyAlive(word: string): boolean { return possiblyAlive.has(word); }
export function independentDecisionReachable(word: string): boolean { return decisionReachable.has(word); }
export function independentClosureActive(word: string): boolean { return closureIndependentActive.has(word); }
export function nativeClosureActive(word: string): boolean { return closureNativeActive.has(word); }
export function nativeClosureTerminal(word: string | undefined): boolean { return word !== undefined && closureNativeTerminal.has(word); }
export function nativeRemovalTerminal(word: string | undefined): boolean { return word !== undefined && removalNativeTerminal.has(word); }
export function nativeTerminal(word: string | undefined): boolean { return word !== undefined && retirementNativeTerminal.has(word); }
export function nativeMeasuredActive(word: string | undefined): boolean { return word !== undefined && measuredNativeActive.has(word); }

export function spawnedPresentation(kind: string, outer: string, native?: string): 'active' | 'inactive' | 'unknown' {
  if (kind === 'native') {
    if (native !== undefined && spawnedNativeActive.has(native)) return 'active';
    if (native !== undefined && spawnedNativeInactive.has(native)) return 'inactive';
    return 'unknown';
  }
  if (spawnedIndependentActive.has(outer)) return 'active';
  if (spawnedIndependentInactive.has(outer)) return 'inactive';
  return 'unknown';
}

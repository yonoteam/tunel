import { expect, it } from 'vitest';
import {
  KNOWN_INDEPENDENT_STATES, KNOWN_NATIVE_STATES, isKnownLifecycleWord,
  independentPossiblyAlive, independentDecisionReachable, spawnedPresentation,
  nativeTerminal, nativeMeasuredActive, independentClosureActive, nativeClosureActive,
  nativeClosureTerminal, nativeRemovalTerminal,
} from '../../src/model/lifecycle-facts.js';

it('preserves each lifecycle fact for known and arbitrary words', () => {
  const independent = ['starting', 'running', 'handing-off', 'handed-off', 'stopped', 'reconfiguring', 'unreachable', 'future-state', ''];
  const native = ['discovered', 'running', 'cancelling', 'completed', 'cancelled', 'failed', 'unknown', 'detached', 'future-state', ''];
  expect(independent.map((w) => [isKnownLifecycleWord('independent', w), independentPossiblyAlive(w), independentDecisionReachable(w), spawnedPresentation('independent', w), independentClosureActive(w)])).toEqual([
    [true,true,true,'active',true], [true,true,true,'active',true], [true,true,false,'active',true],
    [true,false,false,'inactive',false], [true,false,false,'inactive',false], [true,true,false,'unknown',true],
    [true,true,false,'unknown',false], [false,false,false,'unknown',false], [false,false,false,'unknown',false],
  ]);
  expect(native.map((w) => [isKnownLifecycleWord('native', w), spawnedPresentation('native', 'running', w), nativeTerminal(w), nativeMeasuredActive(w), nativeClosureActive(w), nativeClosureTerminal(w), nativeRemovalTerminal(w)])).toEqual([
    [true,'active',false,true,true,false,false], [true,'active',false,true,true,false,false],
    [true,'active',false,false,true,false,false], [true,'inactive',true,false,false,true,true],
    [true,'inactive',true,false,false,true,true], [true,'inactive',true,false,false,true,true],
    [true,'unknown',false,false,false,false,false], [true,'inactive',true,false,false,true,true],
    [false,'unknown',false,false,false,false,false], [false,'unknown',false,false,false,false,false],
  ]);
  expect([...KNOWN_INDEPENDENT_STATES].sort()).toEqual(independent.slice(0, 7).sort());
  expect([...KNOWN_NATIVE_STATES].sort()).toEqual(native.slice(0, 8).sort());
  expect([spawnedPresentation('native', 'running'), spawnedPresentation('future-kind', 'running'), nativeTerminal(undefined), nativeMeasuredActive(undefined), nativeClosureTerminal(undefined), nativeRemovalTerminal(undefined)]).toEqual(['unknown', 'active', false, false, false, false]);
});

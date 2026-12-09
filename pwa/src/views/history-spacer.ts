const RESERVE_PX = 50_000;

/**
 * Positive prefix growth spends reserve. Position changes account for the final
 * reserve as well as the measured prefix. An exhausted moving pane cannot draw.
 */
export function historySpacerAdjustment(
  reserve: number, prefixDelta: number, hasEarlier: boolean, settled: boolean,
): { reserve: number; correction: number } | null {
  const compensated = reserve - prefixDelta;
  if (!settled) {
    return compensated >= 0 ? { reserve: compensated, correction: 0 } : null;
  }

  let next = compensated;
  if (!hasEarlier) next = 0;
  else if (compensated < RESERVE_PX / 2 || compensated > RESERVE_PX * 1.5) next = RESERVE_PX;
  return { reserve: next, correction: next - compensated };
}

interface SpacerGate {
  settled(): boolean;
  write(top: number): boolean;
}

interface SpacerPatch {
  apply(): void;
  rollback(): void;
  anchorTop(): number | undefined;
}

export function createHistorySpacer(pane: HTMLElement, gate: SpacerGate) {
  const view = pane.ownerDocument.defaultView!;
  const style = view.getComputedStyle(pane);
  if (style.position === 'static') pane.style.position = 'relative';
  pane.style.overflowAnchor = 'none';
  const spacer = pane.ownerDocument.createElement('div');
  spacer.setAttribute('data-history-spacer', '');
  spacer.setAttribute('aria-hidden', 'true');
  Object.assign(spacer.style, {
    height: '0px', flex: 'none', pointerEvents: 'none',
    marginBlockEnd: `-${parseFloat(style.rowGap) || 0}px`,
  });
  pane.prepend(spacer);
  let reserve = 0;

  return {
    height: () => reserve,
    apply(hasEarlier: boolean, patch: SpacerPatch): boolean {
      const reading = patch.anchorTop();
      const top = pane.scrollTop;
      const height = pane.scrollHeight;
      const previousMax = Math.max(0, height - pane.clientHeight);
      const viewport = pane.getBoundingClientRect();
      const lastBottom = pane.lastElementChild!.getBoundingClientRect().bottom;
      // The trailing inset includes padding and any generated thinking strip.
      const bottomInset = previousMax > 0
        ? Math.max(0, height - (lastBottom - viewport.top + top - pane.clientTop))
        : parseFloat(view.getComputedStyle(pane).paddingBottom) || 0;
      const settled = gate.settled();
      const guard = pane.ownerDocument.createElement('div');
      // Keep the previous scroll extent while measuring a tentative trim.
      Object.assign(guard.style, {
        position: 'absolute', top: `${height}px`, width: '1px', height: '1px', pointerEvents: 'none',
      });
      guard.setAttribute('aria-hidden', 'true');
      guard.setAttribute('data-history-measure', '');
      pane.append(guard);
      try {
        patch.apply();
        const landed = patch.anchorTop();
        const delta = reading === undefined || landed === undefined ? 0 : landed - reading;
        const needsRebase = !hasEarlier || reserve === 0 || delta === 0 || reserve < delta;
        const adjustment = historySpacerAdjustment(reserve, delta, hasEarlier, settled && needsRebase);
        if (!adjustment) {
          patch.rollback();
          return false;
        }
        const last = guard.previousElementSibling;
        const bottom = last?.getBoundingClientRect().bottom ?? viewport.top;
        const proposedMax = viewport.height > 0 ? Math.max(0, Math.floor(
          bottom - viewport.top + top - pane.clientTop + bottomInset
          + adjustment.reserve - reserve - pane.clientHeight,
        )) : previousMax;
        if (!settled && top > proposedMax && proposedMax < previousMax) {
          patch.rollback();
          return false;
        }
        spacer.style.height = `${adjustment.reserve}px`;
        const desired = Math.max(0, Math.min(top + adjustment.correction, proposedMax));
        if (adjustment.correction !== 0 && desired !== top && !gate.write(desired)) {
          spacer.style.height = `${reserve}px`;
          patch.rollback();
          return false;
        }
        reserve = adjustment.reserve;
        return true;
      } finally {
        guard.remove();
      }
    },
    close() {
      spacer.remove();
    },
  };
}

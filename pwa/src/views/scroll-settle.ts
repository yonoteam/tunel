const QUIET_MS = 150;
const QUIET_FRAMES = 8;

export function scrollInRange(pane: HTMLElement): boolean {
  return pane.scrollTop >= 0 && pane.scrollTop <= Math.max(0, pane.scrollHeight - pane.clientHeight);
}

export function observeScrollSettlement(pane: HTMLElement, changed: (settled: boolean) => void, nativeEnd = 'onscrollend' in pane) {
  const life = new AbortController();
  const options = { passive: true, signal: life.signal };
  let previous = pane.scrollTop;
  let lastMotion = -Infinity;
  let ended = true;
  let fingers = 0;
  let echo: number | undefined;
  let echoed = false;
  let quietFrames = 0;
  let frame: number | undefined;
  let timer: ReturnType<typeof setTimeout> | undefined;
  const win = pane.ownerDocument.defaultView!;

  function settledAt(now: number): boolean {
    return fingers === 0 && scrollInRange(pane)
      && (ended || (!nativeEnd && quietFrames >= QUIET_FRAMES))
      && now - lastMotion >= QUIET_MS;
  }
  const settled = () => settledAt(performance.now());

  // One reading of the clock decides both what `changed` is told and whether
  // to wake again: two readings can straddle the quiet mark, and then the
  // first says not yet while the second says no need to wake.
  function wake(): void {
    clearTimeout(timer);
    timer = undefined;
    const now = performance.now();
    const quiet = settledAt(now);
    changed(quiet);
    if (life.signal.aborted || fingers || quiet) return;
    if (!nativeEnd && quietFrames < QUIET_FRAMES && frame === undefined && win.requestAnimationFrame) {
      frame = win.requestAnimationFrame(() => {
        frame = undefined;
        const top = pane.scrollTop;
        if (top !== previous) motion(top);
        else quietFrames++;
        wake();
      });
    }
    const remaining = QUIET_MS - (now - lastMotion);
    if (remaining > 0) timer = setTimeout(wake, remaining);
  }

  function motion(top: number): void {
    previous = top;
    lastMotion = performance.now();
    ended = false;
    quietFrames = 0;
    echo = undefined;
  }

  pane.addEventListener('scroll', () => {
    const top = pane.scrollTop;
    echoed = echo !== undefined && top === echo && fingers === 0;
    if (echoed) {
      echo = undefined;
      return;
    }
    motion(top);
    wake();
  }, options);
  pane.addEventListener('scrollend', () => {
    ended = true;
    wake();
  }, options);
  const contact = (event: TouchEvent) => {
    fingers = event.touches.length;
    echo = undefined;
    lastMotion = performance.now();
    quietFrames = 0;
    wake();
  };
  pane.addEventListener('touchstart', contact, options);
  pane.addEventListener('touchend', contact, options);
  pane.addEventListener('touchcancel', contact, options);

  return {
    settled,
    echoed: () => echoed,
    write(top: number): boolean {
      if (!settled()) return false;
      pane.scrollTop = top;
      previous = echo = pane.scrollTop;
      return true;
    },
    close() {
      life.abort();
      clearTimeout(timer);
      if (frame !== undefined) win.cancelAnimationFrame(frame);
    },
  };
}

// A jsdom demand uses fixed row heights in the window drawn before the scroll.
export function positionHistoryRows(tail: HTMLElement): void {
  tail.querySelectorAll(':scope > [data-history-row]').forEach((row, i) => {
    row.getBoundingClientRect = () => DOMRect.fromRect({ y: i * 40 - tail.scrollTop, height: 40 });
  });
}

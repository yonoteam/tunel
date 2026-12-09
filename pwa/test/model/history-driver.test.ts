import { expect, test, vi } from 'vitest';
import { HistoryDriver } from '../../src/model/history-driver.js';

function driver() {
  const read = vi.fn();
  const cancelRead = vi.fn();
  const history = new HistoryDriver({ changed: () => {}, read, cancelRead, later: () => () => {} });
  return { history, read, cancelRead };
}

// The movement stays near the older end of the drawn window.
test('a small downward scroll during an earlier load at the newest end leaves the load running', () => {
  const { history, read, cancelRead } = driver();
  history.approach({ viewport: 800, height: 3000, drawnRows: 300, first: 0, last: 79 }, 'older', true);
  expect(read).toHaveBeenCalledTimes(1);
  history.approach({ viewport: 800, height: 3000, drawnRows: 300, first: 1, last: 80 }, 'newer', true);
  expect(cancelRead).not.toHaveBeenCalled();
  expect(history.state.demand?.direction).toBe('older');
  expect(history.status).toBe('Loading earlier messages.');
});

// The reader can see both thirds in a short window.
test('a small downward scroll in a short window at the newest end leaves the earlier load running', () => {
  const { history, read, cancelRead } = driver();
  history.approach({ viewport: 800, height: 1000, drawnRows: 300, first: 0, last: 239 }, 'older', true);
  expect(read).toHaveBeenCalledTimes(1);
  history.approach({ viewport: 800, height: 1000, drawnRows: 300, first: 1, last: 240 }, 'newer', true);
  expect(cancelRead).not.toHaveBeenCalled();
  expect(history.state.demand?.direction).toBe('older');
  expect(history.status).toBe('Loading earlier messages.');
});

test('a reversal toward an edge that itself needs loading cancels the earlier load and starts that one', () => {
  const { history, read, cancelRead } = driver();
  history.committed(false, false);
  history.approach({ viewport: 800, height: 3000, drawnRows: 300, first: 0, last: 79 }, 'older', true);
  history.approach({ viewport: 800, height: 3000, drawnRows: 300, first: 210, last: 289 }, 'newer', true);
  expect(cancelRead).toHaveBeenCalledTimes(1);
  expect(read.mock.calls).toEqual([['older'], ['newer']]);
  expect(history.state.demand?.direction).toBe('newer');
});

test.each(['older', 'newer'] as const)('genuine reversal cancels an %s ask at a confirmed opposite edge', (direction) => {
  const { history, read, cancelRead } = driver();
  const older = direction === 'older';
  history.committed(!older, older);
  history.approach({ viewport: 800, height: 3000, drawnRows: 300, first: older ? 0 : 210, last: older ? 79 : 289 }, direction, true);
  history.approach({ viewport: 800, height: 3000, drawnRows: 300, first: older ? 210 : 0, last: older ? 289 : 79 }, older ? 'newer' : 'older', true);
  expect(cancelRead).toHaveBeenCalledTimes(1);
  expect(history.state.demand).toBeNull();
  expect(read).toHaveBeenCalledTimes(1);
});

test('an eviction rejection parks until eligible reader movement', () => {
  const { history, read, cancelRead } = driver();
  const geometry = { viewport: 800, height: 3000, drawnRows: 300, first: 0, last: 79 };
  history.approach(geometry, 'older', true);
  history.dispatch({ kind: 'reject-window' });
  expect(cancelRead).toHaveBeenCalledTimes(1);
  expect(history.status).toBeNull();
  history.approach(geometry, 'older', false);
  history.approach(geometry, 'older', false);
  expect(read).toHaveBeenCalledTimes(1);
  history.approach(geometry, 'older', true);
  expect(read).toHaveBeenCalledTimes(2);
});

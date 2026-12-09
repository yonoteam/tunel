import { conversationChannel } from '../../src/model/workspaces.js';
import { renderSession, type SessionState } from '../../src/views/session.js';
import { ResidentHistoryWindow } from '../../src/views/session-tail.js';
import type { Handlers } from '../../src/views/types.js';

const windows = new WeakMap<HTMLElement, { modelId: string; history: ResidentHistoryWindow }>();

export function renderSessionFixture(
  root: HTMLElement, modelId: string, state: SessionState, handlers: Handlers, history?: ResidentHistoryWindow,
): void {
  if (!history) {
    let entry = windows.get(root);
    if (entry?.modelId !== modelId) {
      entry?.history.close();
      history = new ResidentHistoryWindow({
        historyBounds: () => undefined,
        readHistoryPage: async () => ({ kind: 'unavailable' }),
      }, conversationChannel(modelId), modelId, () => {});
      entry = { modelId, history };
      windows.set(root, entry);
    }
    history = entry.history;
  }
  renderSession(root, modelId, state, handlers, history);
}

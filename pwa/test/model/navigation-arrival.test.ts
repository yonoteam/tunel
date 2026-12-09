// Returning to a conversation asks again for each record the phone could not
// join. The shell compares the conversation drawn last with the one on
// screen now; these tests cover that comparison for each route.
import { test, expect } from 'vitest';
import {
  initialNavigation, openSession, openFiles, closeFiles, openFile, fileBack, openCompact,
  openSpawnedPane, showConversationPane, back, chatOnScreen, arrivedAtChat, NOT_EDITED,
} from '../../src/model/navigation.js';

const inChat = openSession(initialNavigation, 'm1').state;
const ask = [{ kind: 'refetch-unjoined', modelId: 'm1' }];

test('opening a resident from the list arrives at its chat', () => {
  expect(arrivedAtChat(null, inChat)).toEqual(ask);
});

test('a redraw of the chat already on screen asks nothing', () => {
  expect(arrivedAtChat('m1', inChat)).toEqual([]);
});

test('Back from a file opened from the chat arrives at the chat', () => {
  const file = openFile(inChat, 'm1', 'plan.txt', { kind: 'chat' }, { screen: 's1' }).state;
  expect(chatOnScreen(file)).toBeNull();
  expect(arrivedAtChat(chatOnScreen(inChat), file)).toEqual([]);
  expect(arrivedAtChat(chatOnScreen(file), fileBack(file, NOT_EDITED).state)).toEqual(ask);
});

test('closing the explorer arrives at the chat', () => {
  const files = openFiles(inChat, 'm1', '').state;
  expect(chatOnScreen(files)).toBeNull();
  expect(arrivedAtChat(chatOnScreen(files), closeFiles(files).state)).toEqual(ask);
});

test('a sheet drawn over the chat does not leave it', () => {
  const sheet = openCompact(inChat, 'm1').state;
  expect(chatOnScreen(sheet)).toBe('m1');
  expect(arrivedAtChat('m1', sheet)).toEqual([]);
});

test('the Spawned pane leaves the conversation, and showing it again arrives', () => {
  const pane = openSpawnedPane(inChat, 'm1').state;
  expect(chatOnScreen(pane)).toBeNull();
  expect(arrivedAtChat(null, showConversationPane(pane, 'm1').state)).toEqual(ask);
});

test('the session list is no chat', () => {
  expect(chatOnScreen(back(inChat).state)).toBeNull();
  expect(arrivedAtChat('m1', back(inChat).state)).toEqual([]);
});

test('switching to another resident arrives at that resident', () => {
  expect(arrivedAtChat('m1', openSession(inChat, 'm2').state)).toEqual([{ kind: 'refetch-unjoined', modelId: 'm2' }]);
});

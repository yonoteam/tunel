// The one order in which the shell picks a screen (`screenRoute`), and the
// name the diagnostics recorder gives each screen from it.
import { expect, test } from 'vitest';
import { initialNavigation, screenRoute, chatOnScreen } from '../../src/model/navigation.js';
import type { NavigationState } from '../../src/model/types.js';
import { shownScreen } from '../../src/diagnostics/sources.js';

const nav = (fields: Record<string, unknown>) => ({ ...initialNavigation, ...fields }) as NavigationState;
const editor = (path: string, from: string) => ({ modelId: 'm1', path, from: { kind: from }, total: 0 });
const inChat = { openModel: 'm1' };

// Mutation: test the preview before the file screen.
test('each_route_is_one_screen_and_has_its_recorded_name', () => {
  const cases: [string, NavigationState, ReturnType<typeof screenRoute>, ReturnType<typeof shownScreen>][] = [
    ['the workspace list', initialNavigation, { kind: 'workspaces' }, { screen: 'workspaces' }],
    ['a conversation', nav(inChat), { kind: 'conversation', modelId: 'm1' }, { screen: 'conversation' }],
    ['the folder browser over a conversation', nav({ ...inChat, browsing: { path: '/w' } }),
      { kind: 'browsing' }, { screen: 'launch' }],
    ['Settings', nav({ settings: true }), { kind: 'settings' }, { screen: 'settings' }],
    ['a found conversation', nav({ ...inChat, found: { ownerId: 'm1', foundId: 'f1' } }),
      { kind: 'found' }, { screen: 'found' }],
    ['the explorer', nav({ ...inChat, files: { modelId: 'm1', path: '', entries: [] } }),
      { kind: 'files' }, { screen: 'explorer' }],
    ['the reader', nav({ ...inChat, files: { modelId: 'm1', path: '', entries: [], file: { path: 'big.log' } } }),
      { kind: 'files' }, { screen: 'reader', file_kind: 'code' }],
    ['a PDF preview over the explorer', nav({ ...inChat, files: { modelId: 'm1', path: '', entries: [] },
      preview: { modelId: 'm1', path: 'out/slides.PDF', from: { kind: 'listing' } } }),
    { kind: 'preview' }, { screen: 'pdf', file_kind: 'pdf' }],
    ['a preview of something else', nav({ preview: { modelId: 'm1', path: 'a.bin', from: { kind: 'chat' } } }),
      { kind: 'preview' }, { screen: 'other' }],
    ['a file in the editor over a preview', nav({ ...inChat, editor: editor('notes.md', 'chat'),
      preview: { modelId: 'm1', path: 'a.pdf', from: { kind: 'chat' } } }),
    { kind: 'editor' }, { screen: 'file-edit', file_kind: 'md' }],
    ['a file on its rendered view', nav({ ...inChat, editor: editor('paper.tex', 'listing'), rendered: true }),
      { kind: 'editor' }, { screen: 'file-rendered', file_kind: 'tex' }],
    ['an app over everything', nav({ ...inChat, settings: true, app: { screen: 's1' }, editor: editor('main.rs', 'chat') }),
      { kind: 'app', source: false }, { screen: 'app' }],
    ['an app with its source in the editor', nav({ ...inChat, app: { screen: 's1' }, editor: editor('index.js', 'app') }),
      { kind: 'app', source: true }, { screen: 'file-edit', file_kind: 'code' }],
    ['an app on its rendered view', nav({ app: { screen: 's1' }, editor: editor('index.html', 'app'), rendered: true }),
      { kind: 'app', source: true }, { screen: 'app' }],
    ['an app\'s source with no app is not the file screen', nav({ ...inChat, editor: editor('index.js', 'app') }),
      { kind: 'conversation', modelId: 'm1' }, { screen: 'conversation' }],
  ];
  for (const [name, state, route, shown] of cases) {
    expect(screenRoute(state), name).toEqual(route);
    expect(shownScreen(state), name).toEqual(shown);
  }
});

test('the_chat_is_on_screen_only_on_the_conversation_route_and_pane', () => {
  expect(chatOnScreen(nav(inChat))).toBe('m1');
  expect(chatOnScreen(nav({ ...inChat, conversationPane: 'spawned' }))).toBeNull();
  expect(chatOnScreen(nav({ ...inChat, settings: true }))).toBeNull();
  expect(chatOnScreen(initialNavigation)).toBeNull();
});

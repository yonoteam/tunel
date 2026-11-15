// @vitest-environment jsdom
import { describe, it, expect, vi, beforeEach } from 'vitest';
import {
  renderPreview, type PreviewView, type PreviewHandlers,
} from '../../src/views/preview.js';

const h: PreviewHandlers & Record<string, ReturnType<typeof vi.fn>> = {
  onClosePreview: vi.fn(),
};

function handlers(): PreviewHandlers {
  return h;
}

beforeEach(() => {
  for (const f of Object.values(h)) f.mockClear();
  document.body.replaceChildren();
});

/** The screen as the operator reaches it: a PDF a resident wrote, its size
 *  known from the listing row that was tapped, and a token the server minted. */
const previewView = (over: Partial<PreviewView> = {}): PreviewView => ({
  modelId: 'dotfiles-db55',
  path: 'drafts/design/state-of-play/state-of-play.pdf',
  total: 58 * 1024,
  kind: 'pdf',
  token: 'abc',
  ...over,
});

/** Mounts the screen and hands back the element it was drawn into.
 *
 *  `renderPreview` takes the root rather than returning a fresh element, as
 *  every other full screen in this app does: it has to reuse the shell it drew
 *  last time. Rebuilding would replace the Open control on every heartbeat,
 *  under the operator's finger. */
function mount(v: PreviewView, hs: PreviewHandlers = h): HTMLElement {
  const root = document.createElement('div');
  document.body.appendChild(root);
  renderPreview(root, v, hs);
  return root;
}

describe('the preview screen', () => {
  // A PDF is the only thing this screen shows, so there is nothing about it
  // to qualify: no switch, no source control, and no sentence of any other
  // kind. The operator, after reading one on their phone, was explicit that a
  // screen reporting its own limits is not a screen worth drawing.
  it('draws no switch, no source control and no sentence over a PDF', () => {
    const root = mount(previewView({ kind: 'pdf' }));
    expect(root.querySelector('[data-scripts-switch]')).toBe(null);
    expect(root.querySelector('[data-preview-scripts]')).toBe(null);
    expect(root.querySelector('[data-preview-source]')).toBe(null);
    expect(root.querySelector('[data-preview-note]')).toBe(null);
    expect(root.querySelector('input')).toBe(null);
  });

  // **A PDF is never framed.** On the operator's phone a framed PDF is its
  // first page and nothing more — no scroll, no zoom — so it is handed to the
  // engine's own viewer instead. This is the assertion that keeps it from
  // quietly coming back: a frame here is the defect they reported.
  it('never frames a PDF', () => {
    const root = mount(previewView({ kind: 'pdf', token: 'abc' }));
    expect(root.querySelector('iframe')).toBe(null);
  });

  // **Nothing but a PDF is a document here.** The parser refuses every other
  // kind before it reaches this screen. If one ever did, it must not be
  // framed and must not be offered: a page a model wrote, drawn on this
  // origin, is what this screen stopped doing.
  it('neither frames nor offers anything that is not a PDF', () => {
    for (const kind of ['html', 'txt', '']) {
      const root = mount(previewView({ kind, token: 'abc' }));
      expect(root.querySelector('iframe'), kind).toBe(null);
      expect(root.querySelector('[data-preview-open]'), kind).toBe(null);
      expect(root.querySelector('a'), kind).toBe(null);
    }
  });

  // The operator, from their phone, with a PDF framed in front of them:
  // *"I cannot zoom in nor out and also I cannot scroll to the second page."*
  // A framed PDF on their phone draws its first page and then stops being a
  // document — no scroll, no zoom, no page two. The engine's own viewer does
  // all three, and the only way to reach it is to stop framing the file, so
  // this control is the whole of the fix.
  // This screen is the **fallback**: a PDF is normally handed to the phone's
  // viewer the moment its token arrives, without this being drawn. It is what
  // the operator sees when that hand-off could not be made — an engine that
  // refused the new context, or a file reached under a name that gave no
  // reason to open one. One control and no explanation: there is nothing to
  // explain, only somewhere to go.
  it('offers one control to the phone\u2019s own viewer, pointing at its own token', () => {
    const root = mount(previewView({ kind: 'pdf', token: 'abc' }));
    const out = root.querySelector('[data-preview-open]') as HTMLAnchorElement;
    expect(out).not.toBe(null);
    expect(out.getAttribute('href')).toBe('/preview/abc');
    // In the body, where the document would have been — not an action in the
    // bar, which holds the way back and nothing else.
    expect(root.querySelector('.filesnav [data-preview-open]')).toBe(null);
    expect(out.closest('.preview-body')).not.toBe(null);
  });

  // **This view, not another one.** The control has to do by hand exactly what
  // the automatic path does — send the view the app is in — because a second
  // context is the design the operator rejected: they launch from the home
  // screen, so the view that appears has no chrome and no way back to the app.
  // A `target` here would quietly recreate the stranding this exists to avoid.
  it('sends this view to the document rather than opening another', () => {
    const root = mount(previewView({ kind: 'pdf', token: 'abc' }));
    const out = root.querySelector('[data-preview-open]') as HTMLAnchorElement;
    expect(out.getAttribute('target')).toBe(null);
    expect(out.getAttribute('href')).toBe('/preview/abc');
  });

  // Nothing to open until the server has minted something. A control pointing
  // at `/preview/undefined` is a control that fails after the tap rather than
  // before it.
  //
  // **Two cases, because one of them tests nothing.** With no kind the control
  // is already refused by the kind gate, so that case never reaches the token
  // at all and stays green with the token guard deleted — the same shape as an
  // ineffective mutation. The second case is the one that pins the guard: a
  // kind that *does* ask for the control, with nothing to point it at.
  it('offers no way out while the ask is still open', () => {
    expect(mount(previewView({ kind: undefined, token: undefined }))
      .querySelector('[data-preview-open]')).toBe(null);
    expect(mount(previewView({ kind: 'pdf', token: undefined }))
      .querySelector('[data-preview-open]')).toBe(null);
  });

  it('goes back to the files it was opened from', () => {
    const root = mount(previewView());
    (root.querySelector('[data-preview-back]') as HTMLElement).click();
    expect(h.onClosePreview).toHaveBeenCalledTimes(1);
  });

  it('says which file this is, and how big', () => {
    const root = mount(previewView({ path: 'docs/report.pdf', kind: 'pdf', total: 1_887_437 }));
    expect(root.querySelector('[data-preview-title]')?.textContent).toBe('report.pdf');
    expect(root.querySelector('[data-preview-path]')?.textContent).toContain('docs/report.pdf');
    expect(root.querySelector('[data-preview-path]')?.textContent).toContain('1.8 MB');
  });

  it('says what was refused rather than showing an empty frame', () => {
    const root = mount(previewView({ refused: 'too_large', total: 40 * 1024 * 1024 }));
    expect(root.querySelector('iframe')).toBe(null);
    expect(root.textContent).toMatch(/40(\.0)? MB/);
  });

  // The whole of what four distinct server-side failures produce, because
  // there is no refusal on this wire: no preview socket configured, no free
  // worker on the control plane, a path the opener will not serve, or a
  // descriptor handoff that failed. The operator is told that nothing came
  // back and that the server's log is where the reason is — not guessed at,
  // and not left as a frame that never loads.
  it('says so when nothing came back at all', () => {
    const root = mount(previewView({ token: undefined, unanswered: true }));
    expect(root.querySelector('iframe')).toBe(null);
    const said = root.querySelector('[data-preview-status]');
    expect(said?.textContent).toBe('Couldn’t open. Try again.');
  });

  // A preview is one round trip to a server that may say nothing, so the wait
  // is a state of its own and has to be visible: an empty screen with a back
  // control is indistinguishable from a preview that has already failed.
  it('says it is waiting before the answer arrives', () => {
    const root = mount(previewView({ token: undefined, kind: undefined }));
    expect(root.querySelector('iframe')).toBe(null);
    expect(root.querySelector('[data-preview-status]')?.textContent).toMatch(/opening/i);
  });

  // The reason this screen takes a root instead of returning a fresh element.
  // `tunel-cp` heartbeats every few seconds and the app re-renders on every
  // frame; a control rebuilt under a finger can be missed mid-tap, which no
  // test that only asserts the control *exists* can tell apart from working.
  it('keeps the same Open control across a re-render, and does not re-point it', () => {
    const root = mount(previewView());
    const first = root.querySelector('[data-preview-open]') as HTMLAnchorElement;
    let writes = 0;
    const set = first.setAttribute.bind(first);
    first.setAttribute = (name: string, value: string) => { writes += 1; set(name, value); };

    renderPreview(root, previewView(), h); // same data, another heartbeat

    expect(root.querySelector('[data-preview-open]')).toBe(first);
    expect(writes).toBe(0);
  });

  // A second preview *is* a different document, and the control has to follow.
  it('re-points the control when a different preview is opened', () => {
    const root = mount(previewView());
    renderPreview(root, previewView({ path: 'docs/other.pdf', token: 'zzz' }), h);
    expect(root.querySelectorAll('[data-preview-open]')).toHaveLength(1);
    expect(root.querySelector('[data-preview-open]')?.getAttribute('href')).toBe('/preview/zzz');
    expect(root.querySelector('[data-preview-title]')?.textContent).toBe('other.pdf');
  });

  // A newer token for the same file, which a second ask produces.
  it('points the kept control at a newer token for the same file', () => {
    const root = mount(previewView());
    const first = root.querySelector('[data-preview-open]');
    renderPreview(root, previewView({ token: 'def' }), h);
    expect(root.querySelector('[data-preview-open]')).toBe(first);
    expect(first?.getAttribute('href')).toBe('/preview/def');
  });

  // Deliberately NOT a jsdom `assertTargets` call. It returns the offenders,
  // so ignoring the return can never fail — and even asserting the return is
  // vacuous here, because jsdom reports zero height and `assertTargets` skips
  // a zero-height control rather than failing it. The 44px guarantee is
  // measured in the device story and in `check:targets`, and nowhere else.
  // What this layer can honestly check is that the controls exist and carry
  // the attributes those two gates select on.
  it('gives every control something the target gates can select', () => {
    const root = mount(previewView());
    expect(root.querySelector('[data-preview-back]')!.tagName).toBe('BUTTON');
    expect(root.querySelector('[data-preview-open]')!.tagName).toBe('A');
  });
});

// The size is a spec element of this screen — the drawn frame carries
// `/drafts/design/…/state-of-play.pdf · 58 KB` — and it is the end of the
// line, which is the end an ellipsis eats. So the path elides in the middle,
// the way the drawing does, and the size is its own element that cannot be
// shrunk away.
//
// `check:targets` cannot catch this by itself: an ellipsis produces no
// overflow, so a clipped size measures as a screen that fits. What it does
// catch, through this screen's `inspect`, is the size's own box running past
// the right edge; what this test catches is the string being built so long
// that it had to be clipped in the first place.
describe('the path line', () => {
  const long = 'drafts/design/state-of-play/history/2026/august/state-of-play.pdf';

  it('keeps the size when the path is too long to show whole', () => {
    const root = mount(previewView({ path: long, total: 58 * 1024 }));
    // The separator belongs to the size, so the two appear and disappear
    // together — a line ending in a lone `·` is a line that lost something.
    expect(root.querySelector('[data-preview-size]')?.textContent).toBe(' · 58 KB');
  });

  it('says nothing where the size is not known, separator and all', () => {
    const root = mount(previewView({ path: long, total: undefined }));
    expect(root.querySelector('[data-preview-size]')?.textContent).toBe('');
  });

  it('elides the middle of a long path, not its end', () => {
    const root = mount(previewView({ path: long, total: 58 * 1024 }));
    const shown = root.querySelector('[data-preview-pathtext]')!.textContent!;
    // The name is what identifies the file and it is last, so it survives…
    expect(shown.endsWith('state-of-play.pdf')).toBe(true);
    // …and so does where the path starts, which is what orients the operator.
    expect(shown.startsWith('/drafts')).toBe(true);
    expect(shown).toContain('…');
    expect(shown.length).toBeLessThan(`/${long}`.length);
  });

  it('leaves a path that fits exactly as it is', () => {
    const root = mount(previewView({ path: 'docs/report.pdf', total: 1_887_437 }));
    expect(root.querySelector('[data-preview-pathtext]')?.textContent).toBe('/docs/report.pdf');
    expect(root.querySelector('[data-preview-size]')?.textContent).toBe(' · 1.8 MB');
  });
});

// Every test at every layer used to match the sentence with a regex, which
// couples a wording change to a test change for no reason. The state is what
// they are about.
describe('the state the screen is in', () => {
  it('names itself, rather than leaving the sentence to be parsed', () => {
    const at = (v: Partial<PreviewView>) =>
      mount(previewView(v)).querySelector('[data-preview-status]')?.getAttribute('data-preview-state');
    expect(at({ token: undefined, kind: undefined })).toBe('opening');
    expect(at({ token: undefined, unanswered: true })).toBe('unanswered');
    expect(at({ token: undefined, refused: 'too_large', total: 40 * 1024 * 1024 })).toBe('refused');
  });
});

// A live region rebuilt is a live region re-announced. The app re-renders on
// every frame — a chat message, an approval, an activity tick — so a screen
// reader would say the sentence again on each of them while the operator
// reads. Asserting the node is the *same* node is the only assertion that
// fails against that: a replacement exists too, and says the same words.
describe('the live regions', () => {
  it('keeps the status line across a re-render rather than rebuilding it', () => {
    const waiting = previewView({ token: undefined, kind: undefined });
    const root = mount(waiting);
    const first = root.querySelector('[data-preview-status]');
    expect(first).not.toBe(null);
    renderPreview(root, waiting, h); // another heartbeat
    expect(root.querySelector('[data-preview-status]')).toBe(first);
  });

  // And the Open control goes when the answer stops being one: a link to a
  // document under a sentence saying nothing came back is a stale capability.
  it('takes the Open control away when there is no document', () => {
    const root = mount(previewView());
    expect(root.querySelector('[data-preview-open]')).not.toBe(null);
    renderPreview(root, previewView({ unanswered: true }), h);
    expect(root.querySelector('[data-preview-open]')).toBe(null);
    expect(root.querySelector('[data-preview-status]')?.getAttribute('data-preview-state'))
      .toBe('unanswered');
  });
});

// The bar: the way back and the file's name, and nothing else.
//
// Asserted as the whole list of controls rather than as "back is present",
// because the claim is about what is *not* there: a test that only looks for
// what it expects cannot fail when something comes back beside it.
describe('the bar', () => {
  const controls = (v: Partial<PreviewView>) =>
    Array.from(mount(previewView(v)).querySelectorAll('.filesnav button, .filesnav input, .filesnav a'))
      .map((b) => (b.getAttribute('data-preview-back') !== null ? 'back'
        : `an unnamed control: ${b.outerHTML}`));

  it('carries the way back alone on a PDF', () => {
    expect(controls({ kind: 'pdf' })).toEqual(['back']);
  });

  it('carries the way back alone while the answer is still out', () => {
    expect(controls({ kind: undefined, token: undefined })).toEqual(['back']);
  });
});

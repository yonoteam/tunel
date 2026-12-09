// @vitest-environment jsdom
// The deploy and root cards share one shape. Before the approve slide: the
// approve slider, then the red decline slider. After it: the PIN box (its
// confirm arrow inside) in the approve slider's place, and the decline slider
// below until the PIN is accepted. Declining is a slide on both cards, never a
// tap, and neither card has a Decline button.
import { test, expect, vi } from 'vitest';
import { approvalControls, renderDeployCard, type DeployCardView, type DeployContext } from '../../src/views/deploy.js';
import { renderRootCard, type RootOverlayView } from '../../src/views/root-card.js';
import type { RootCard } from '../../src/model/root.js';
import type { Handlers } from '../../src/views/types.js';
import { slide, tapKnob } from '../gesture.js';

const NOW = 1_700_000_000_000;
const DEPLOY: DeployCardView = {
  request_id: 'req-1', bundle_sha256: 'a1'.repeat(32), serial: 7,
  targets: [{ name: 'tunneld', bytes: 5_400_000 }],
  staged_at: NOW - 60_000, expires_at: NOW + 30 * 60_000, provenance: 'unit',
  claimed_summary: 'a summary',
};
const ROOT: RootCard = { request_id: 'rr-1', argv: ['/usr/bin/id'], cwd: '/', requested_at: 1, expires_at: 2 };

function handlers(): Handlers {
  return {
    onDeployApprove: vi.fn(), onDeployDecline: vi.fn(), onRootApprove: vi.fn(), onRootDecline: vi.fn(),
  } as unknown as Handlers;
}

interface Card {
  readonly kind: 'deploy' | 'root';
  readonly node: HTMLElement;
  readonly redraw: (over: Partial<DeployContext> & Partial<RootOverlayView>) => HTMLElement;
}

function deployCard(h: Handlers, ctx: Partial<DeployContext> = {}): Card {
  const node = renderDeployCard(DEPLOY, h, { now: NOW, previous: null, ...ctx });
  return {
    kind: 'deploy', node,
    redraw: (over) => renderDeployCard(DEPLOY, h, { now: NOW, previous: node, ...over }),
  };
}

function rootCard(h: Handlers, view: Partial<RootOverlayView> = {}): Card {
  const node = renderRootCard(ROOT, { card: ROOT, ...view }, h, null);
  return {
    kind: 'root', node,
    redraw: (over) => renderRootCard(ROOT, { card: ROOT, ...over }, h, node),
  };
}

const cards = [['deploy', deployCard], ['root', rootCard]] as const;

/** The approve section's controls as drawn, top to bottom, ignoring the
 *  status lines and anything hidden. */
function drawn(card: Card): string[] {
  const section = card.node.querySelector(`[data-${card.kind}-approve-section]`)!;
  return Array.from(section.children).filter((c) => !(c as HTMLElement).hidden).flatMap((c) => {
    if (c.hasAttribute(`data-${card.kind}-slide`)) return ['approve'];
    if (c.classList.contains('pin-box')) return ['pin box'];
    if (c.hasAttribute(`data-${card.kind}-decline`)) return ['decline'];
    return [];
  });
}

const sel = (card: Card, what: 'slide' | 'decline' | 'pin' | 'submit') =>
  card.node.querySelector(`[data-${card.kind}-${what}]`) as HTMLElement;

// Mutation: append the decline slider before the approve slider; the order
// assertion fails.
test.each(cards)('the %s card: approve slider, then the red decline slider, and no Decline button', (_k, make) => {
  const card = make(handlers());
  expect(drawn(card)).toEqual(['approve', 'decline']);
  expect(sel(card, 'decline').classList.contains('slider--halt')).toBe(true);
  const buttons = Array.from(card.node.querySelectorAll(`[data-${card.kind}-approve-section] button`));
  expect(buttons.every((b) => b.closest('.pin-box') !== null)).toBe(true);
});

// Mutation: leave the approve slider visible after it is slid; the drawn
// controls read approve, pin box, decline.
test.each(cards)('the %s card: the approve slide gives way to the PIN box with its arrow inside', (_k, make) => {
  const card = make(handlers());
  slide(sel(card, 'slide'));
  expect(drawn(card)).toEqual(['pin box', 'decline']);
  const box = card.node.querySelector('.pin-box')!;
  const go = sel(card, 'submit');
  expect(box.contains(go)).toBe(true);
  expect(box.contains(sel(card, 'pin'))).toBe(true);
  // The arrow carries its action's name for assistive technology.
  expect(go.getAttribute('aria-label')).toBeTruthy();
  expect(go.getAttribute('aria-label')).toBe(go.title);
});

// Mutation: call the handler from a click listener on the track; the tap
// declines.
test.each(cards)('the %s card is declined by a slide and never by a touch', (_k, make) => {
  const h = handlers();
  const card = make(h);
  const decline = h[card.kind === 'deploy' ? 'onDeployDecline' : 'onRootDecline'] as ReturnType<typeof vi.fn>;
  tapKnob(sel(card, 'decline'));
  (sel(card, 'decline')).click();
  expect(decline).not.toHaveBeenCalled();
  slide(sel(card, 'decline'));
  expect(decline).toHaveBeenCalledTimes(1);
  expect(decline.mock.calls[0]![0]).toEqual(card.kind === 'deploy' ? 'req-1'
    : { request_id: ROOT.request_id, argv: ROOT.argv, cwd: ROOT.cwd });
});

// Mutation: drop the keydown listener; nothing is approved.
test.each(cards)('the %s card: Enter in the PIN box confirms the typed PIN', (_k, make) => {
  const h = handlers();
  const card = make(h);
  slide(sel(card, 'slide'));
  const pin = sel(card, 'pin') as HTMLInputElement;
  pin.value = '4242';
  pin.dispatchEvent(new Event('input'));
  pin.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
  const approve = h[card.kind === 'deploy' ? 'onDeployApprove' : 'onRootApprove'] as ReturnType<typeof vi.fn>;
  expect(approve).toHaveBeenCalledTimes(1);
  expect(approve.mock.calls[0]!.at(-1)).toBe('4242');
});

// Mutation: leave decline available while verifying.
test.each(cards)('the %s card: decline waits while the PIN is checked', (_k, make) => {
  const h = handlers();
  const card = make(h);
  slide(sel(card, 'slide'));
  const node = card.redraw({ verifying: true });
  expect(node).toBe(card.node);
  expect(drawn(card)).toEqual(['pin box', 'decline']);
  expect(sel(card, 'decline').getAttribute('aria-disabled')).toBe('true');
  slide(sel(card, 'decline'));
  expect(h[card.kind === 'deploy' ? 'onDeployDecline' : 'onRootDecline']).not.toHaveBeenCalled();
});

// Mutation: drop `decline.hidden = approved`.
test('the deploy card holds its sliders while declining and drops decline once approved', () => {
  const card = deployCard(handlers());
  card.redraw({ declining: true });
  expect(sel(card, 'decline').getAttribute('aria-disabled')).toBe('true');
  expect(sel(card, 'slide').getAttribute('aria-disabled')).toBe('true');
  card.redraw({ declining: false });
  expect(sel(card, 'decline').getAttribute('aria-disabled')).toBe('false');
  slide(sel(card, 'slide'));
  card.redraw({ approved: true });
  expect(drawn(card)).toEqual(['pin box']);
});

// A view built without a decline handler offers no inert decline control.
test('a deploy card without a decline handler draws no decline slider', () => {
  const card = deployCard({ onDeployApprove: vi.fn() } as unknown as Handlers);
  expect(drawn(card)).toEqual(['approve']);
});

// Mutations of each refresh assignment, focus and callback forwarding must fail
// this direct contract, independently of either card's availability policy.
test('shared approval controls apply each state and forward deliberate actions', () => {
  type State = Parameters<ReturnType<typeof approvalControls>['refresh']>[0];
  const idle: State = {
    armed: false, approveMovable: true, pinEnabled: false, submitEnabled: false,
    declineVisible: true, declineMovable: true,
  };
  const armed: State = { ...idle, armed: true, pinEnabled: true };
  const onPinSubmit = vi.fn();
  const onDecline = vi.fn();
  const onArmed = vi.fn(() => controls.refresh(armed));
  const options = {
    approveLabel: 'approve', caption: 'caption', slideClass: 'test-approve',
    pinLabel: 'submit', declineLabel: 'decline',
    onArmed, onPinSubmit, onDecline,
    attrs: { slide: 'data-test-slide', pin: 'data-test-pin', submit: 'data-test-submit', decline: 'data-test-decline' },
  };
  const controls = approvalControls(options);
  const host = document.createElement('div');
  host.append(controls.slider, controls.pinField, controls.decline!);
  document.body.appendChild(host);
  const submit = host.querySelector(`[${options.attrs.submit}]`) as HTMLButtonElement;
  const snapshot = () => ({
    sliderShown: !controls.slider.hidden, pinShown: !controls.pinField.hidden,
    approveAvailable: controls.slider.getAttribute('aria-disabled'),
    pinDisabled: controls.pinInput.disabled, submitDisabled: submit.disabled,
    declineShown: !controls.decline!.hidden, declineAvailable: controls.decline!.getAttribute('aria-disabled'),
  });
  try {
    controls.refresh(idle);
    expect(snapshot()).toEqual({
      sliderShown: true, pinShown: false, approveAvailable: 'false', pinDisabled: true,
      submitDisabled: true, declineShown: true, declineAvailable: 'false',
    });
    for (const [node, marker] of [
      [controls.slider, options.attrs.slide], [controls.pinInput, options.attrs.pin],
      [submit, options.attrs.submit], [controls.decline!, options.attrs.decline],
    ] as const) expect(node.hasAttribute(marker)).toBe(true);
    expect(controls.slider.querySelector('.slider-label')!.textContent).toBe(options.approveLabel);
    expect(controls.slider.querySelector('.slider-cap')!.textContent).toBe(options.caption);
    expect(controls.slider.classList.contains(options.slideClass)).toBe(true);
    expect(controls.decline!.querySelector('.slider-label')!.textContent).toBe(options.declineLabel);
    expect(controls.pinInput.placeholder).toBe('PIN');
    expect(submit.getAttribute('aria-label')).toBe(options.pinLabel);
    expect(submit.title).toBe(options.pinLabel);
    submit.click();
    tapKnob(controls.slider);
    controls.decline!.click();
    expect(onArmed).not.toHaveBeenCalled();
    expect(onPinSubmit).not.toHaveBeenCalled();
    expect(onDecline).not.toHaveBeenCalled();

    slide(controls.slider);
    expect(onArmed).toHaveBeenCalledTimes(1);
    expect(document.activeElement).toBe(controls.pinInput);
    expect(snapshot()).toEqual({
      sliderShown: false, pinShown: true, approveAvailable: 'false', pinDisabled: false,
      submitDisabled: true, declineShown: true, declineAvailable: 'false',
    });
    controls.pinInput.value = '12ab34';
    controls.pinInput.dispatchEvent(new Event('input'));
    expect(controls.pinInput.value).toBe('1234');
    const accepted: State = { ...armed, submitEnabled: true, declineVisible: false };
    const states: [string, State, ReturnType<typeof snapshot>][] = [
      ['PIN checking', { ...armed, approveMovable: false, pinEnabled: false, declineMovable: false }, {
        sliderShown: false, pinShown: true, approveAvailable: 'true', pinDisabled: true,
        submitDisabled: true, declineShown: true, declineAvailable: 'true',
      }],
      ['PIN accepted', accepted, {
        sliderShown: false, pinShown: true, approveAvailable: 'false', pinDisabled: false,
        submitDisabled: false, declineShown: false, declineAvailable: 'false',
      }],
      ['decline in flight', { ...idle, approveMovable: false, declineMovable: false }, {
        sliderShown: true, pinShown: false, approveAvailable: 'true', pinDisabled: true,
        submitDisabled: true, declineShown: true, declineAvailable: 'true',
      }],
    ];
    for (const [name, state, expected] of states) {
      controls.refresh(state);
      expect(snapshot(), name).toEqual(expected);
      expect(controls.pinInput.value, name).toBe('1234');
      expect(host.querySelector(`[${options.attrs.pin}]`), name).toBe(controls.pinInput);
      if (!state.submitEnabled) {
        submit.click();
        controls.pinInput.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
      }
      if (!state.approveMovable) slide(controls.slider);
      if (!state.declineMovable) slide(controls.decline!);
    }
    expect(onArmed).toHaveBeenCalledTimes(1);
    expect(onPinSubmit).not.toHaveBeenCalled();
    expect(onDecline).not.toHaveBeenCalled();

    controls.refresh({ ...armed, submitEnabled: true });
    submit.click();
    controls.pinInput.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    expect(onPinSubmit.mock.calls).toEqual([['1234'], ['1234']]);
    slide(controls.decline!);
    expect(onDecline).toHaveBeenCalledTimes(1);
    const withoutDecline = approvalControls({ ...options, onDecline: undefined });
    withoutDecline.refresh(accepted);
    expect(withoutDecline.decline).toBeNull();
  } finally {
    host.remove();
  }
});

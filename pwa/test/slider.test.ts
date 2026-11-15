// @vitest-environment jsdom
//
// The slide-to-confirm control, on its own. Both of the actions it guards are
// unretractable — a stop ends a resident mid-work, a send puts a half-typed
// line into a working harness's stdin — so what has to be shown here is not
// that a slider exists but that it *refuses a tap and accepts a slide*.
import { describe, it, expect, vi } from 'vitest';
import { slideToConfirm, setSlideLabel, SLIDE_THRESHOLD, KNOB_INSET } from '../src/views/slider.js';
import { slide, tapKnob, strayRelease, cancel, slideOffTheKnob, knobOf, TRACK_WIDTH } from './gesture.js';

function track(onConfirm: () => void): HTMLElement {
  const t = slideToConfirm({ label: 'Send', className: 'slider--send', onConfirm });
  Object.defineProperty(t, 'clientWidth', { value: TRACK_WIDTH, configurable: true });
  return t;
}

const key = (t: HTMLElement, type: 'keydown' | 'keyup', k: string): void => {
  t.dispatchEvent(new KeyboardEvent(type, { key: k, bubbles: true }));
};

describe('slide to confirm', () => {
  // A tap is a press, a release, and the `click` a browser synthesises behind
  // them — all three, or this would not see a stray click listener.
  it('does not fire on a tap', () => {
    const fired = vi.fn();
    tapKnob(track(fired));
    expect(fired).not.toHaveBeenCalled();
  });

  it('does not fire on a short drag, and snaps back', () => {
    const fired = vi.fn();
    const t = track(fired);
    slide(t, SLIDE_THRESHOLD - 0.2);
    expect(fired).not.toHaveBeenCalled();
    expect(t.getAttribute('data-slider')).toBe('idle');
  });

  it('fires when the knob is carried past the threshold and released', () => {
    const fired = vi.fn();
    slide(track(fired), 1);
    expect(fired).toHaveBeenCalledTimes(1);
  });

  // Held past the threshold, the control has to say so before the finger comes
  // off it — otherwise the only way to learn whether the swipe was far enough
  // is to let go and find out.
  it('says it is armed while the knob is held past the threshold', () => {
    const t = track(() => {});
    slide(t, 1, false);
    expect(t.getAttribute('data-slider')).toBe('armed');
    cancel(t);
  });

  // The failure this control ships with if nothing catches it: dragging *is*
  // moving the finger off the 44px knob, so once the pointer stream stops
  // being delivered to the knob the gesture dies halfway down the track. The
  // capture is what normally keeps it, and this is what happens when the
  // browser refuses the capture — a real `NotFoundError` from
  // `setPointerCapture`, forced here so the fallback is the only thing left.
  it('still confirms when the capture is refused and the drag leaves the knob', () => {
    const fired = vi.fn();
    const t = track(fired);
    document.body.appendChild(t);
    const elsewhere = document.createElement('div');
    document.body.appendChild(elsewhere);
    const knob = knobOf(t);
    let refusals = 0;
    Object.defineProperty(knob, 'setPointerCapture', {
      configurable: true,
      value: () => { refusals += 1; throw new DOMException('no capture here', 'NotFoundError'); },
    });

    slideOffTheKnob(t, elsewhere, 1);

    expect(refusals).toBe(1);              // the refusal really happened
    expect(fired).toHaveBeenCalledTimes(1);
    t.remove();
    elsewhere.remove();
  });

  // And it does not answer to the whole screen afterwards: the fallback is
  // bound for the length of one gesture and taken off when it ends.
  it('stops listening to the document once the gesture is over', () => {
    const fired = vi.fn();
    const t = track(fired);
    document.body.appendChild(t);
    const elsewhere = document.createElement('div');
    document.body.appendChild(elsewhere);
    slideOffTheKnob(t, elsewhere, 1);
    expect(fired).toHaveBeenCalledTimes(1);

    // A whole second gesture performed nowhere near the control. Nothing was
    // pressed on the knob, so nothing may be confirmed by it.
    elsewhere.dispatchEvent(new MouseEvent('pointermove', { clientX: 400, bubbles: true }));
    elsewhere.dispatchEvent(new MouseEvent('pointerup', { clientX: 400, bubbles: true }));
    expect(fired).toHaveBeenCalledTimes(1);
    t.remove();
    elsewhere.remove();
  });

  it('two separate gestures are two sends', () => {
    const fired = vi.fn();
    const t = track(fired);
    slide(t, 1);
    slide(t, 1);
    expect(fired).toHaveBeenCalledTimes(2);
  });

  // The property the test above is named after but does not check: one press,
  // one release, one send — even when a second release arrives behind it, the
  // way an overlapping event path or a late capture release produces one.
  it('cannot be fired twice by one gesture', () => {
    const fired = vi.fn();
    const t = track(fired);
    slide(t, 1);
    strayRelease(t);
    expect(fired).toHaveBeenCalledTimes(1);
  });

  // The knob has to arrive where the fill does. A percentage inside
  // `translateX()` resolves against the knob's own width, so the obvious
  // spelling moves a 44px knob 44px and leaves it stranded a fifth of the way
  // along a phone-width track while the fill swept past it.
  it('carries the knob the whole span of the track, not its own width', () => {
    const t = track(() => {});
    const knob = knobOf(t);
    Object.defineProperty(knob, 'offsetWidth', { value: 44, configurable: true });
    const span = TRACK_WIDTH - 44 - KNOB_INSET * 2;
    // Read at the far end, with the knob still held: a release snaps it home.
    slide(t, 1, false);
    expect(knob.style.transform).toBe(`translateX(${span}px)`);
    expect(knob.style.transform).not.toContain('%');
    cancel(t);
  });

  // The resting look is one look. Set at construction rather than left for the
  // first gesture to establish, or the control has one appearance until it is
  // first touched and a different one for the rest of its life.
  it('rests the same way before it is ever touched as after', () => {
    const t = track(() => {});
    const knob = knobOf(t);
    const atRest = { transform: knob.style.transform, fill: (t.firstElementChild as HTMLElement).style.width };
    expect(atRest.transform).not.toBe('');
    expect(atRest.fill).not.toBe('');

    slide(t, 1);
    expect(knob.style.transform).toBe(atRest.transform);
    expect((t.firstElementChild as HTMLElement).style.width).toBe(atRest.fill);
  });

  it('snaps the knob home when the drag was too short', () => {
    const t = track(() => {});
    const knob = knobOf(t);
    slide(t, SLIDE_THRESHOLD - 0.2);
    expect(knob.style.transform).toBe('translateX(0px)');
  });

  it('will not fire while it is disabled', () => {
    const fired = vi.fn();
    const t = track(fired);
    t.setAttribute('aria-disabled', 'true');
    slide(t, 1);
    expect(fired).not.toHaveBeenCalled();
  });

  // A gesture nobody can perform is a wall, so there is a keyboard path — but
  // it is a second door into the same room, not a way around the lock. A
  // control that refuses a finger and accepts a Return key is not disabled.
  it('will not fire from the keyboard while it is disabled either', () => {
    const fired = vi.fn();
    const t = track(fired);
    t.setAttribute('aria-disabled', 'true');
    key(t, 'keydown', 'Enter');
    key(t, 'keyup', ' ');
    expect(fired).not.toHaveBeenCalled();

    t.setAttribute('aria-disabled', 'false');
    key(t, 'keydown', 'Enter');
    expect(fired).toHaveBeenCalledTimes(1);
  });

  // What a native button does, and the reason it does it: Space acts on the
  // way up, so a key held down by mistake can still be escaped by moving focus
  // away before it is released.
  it('acts on Enter down and on Space up, the way a button does', () => {
    const fired = vi.fn();
    const t = track(fired);

    key(t, 'keydown', ' ');
    expect(fired).not.toHaveBeenCalled();   // still holding it down
    key(t, 'keyup', ' ');
    expect(fired).toHaveBeenCalledTimes(1);

    key(t, 'keydown', 'Enter');
    expect(fired).toHaveBeenCalledTimes(2);
    key(t, 'keyup', 'Enter');
    expect(fired).toHaveBeenCalledTimes(2); // and not twice for the one press
  });

  it('says what it does, for anyone listening rather than looking', () => {
    const t = track(() => {});
    expect(t.getAttribute('role')).toBe('button');
    expect(t.getAttribute('aria-label')).toContain('Send');
  });

  // An aria-label masks the text inside the element it is on, so the caption
  // under the label — the one thing that says a stop can be undone — reaches a
  // screen reader only by being pointed at.
  it('has its caption announced rather than swallowed by its own label', () => {
    const t = slideToConfirm({
      label: 'Stop', caption: 'you can pick it up again',
      className: 'slider--halt', onConfirm: () => {},
    });
    const describedBy = t.getAttribute('aria-describedby');
    expect(describedBy).toBeTruthy();
    const cap = t.querySelector(`#${describedBy}`) as HTMLElement;
    expect(cap.textContent).toBe('you can pick it up again');
  });

  // Two of these on one screen must not describe the same node.
  it('gives each caption an id of its own', () => {
    const one = slideToConfirm({ label: 'Stop', caption: 'a', className: 'x', onConfirm: () => {} });
    const two = slideToConfirm({ label: 'Stop', caption: 'b', className: 'x', onConfirm: () => {} });
    expect(one.getAttribute('aria-describedby')).not.toBe(two.getAttribute('aria-describedby'));
  });

  it('renames itself on the screen and to a screen reader together', () => {
    const t = track(() => {});
    setSlideLabel(t, 'Stop');
    expect(t.querySelector('.slider-label')?.textContent).toBe('Stop');
    expect(t.getAttribute('aria-label')).toContain('Stop');
    expect(t.getAttribute('aria-label')).not.toContain('Send');
  });

  // A finger on the knob must never become a scroll of whatever container
  // holds the slider: on the landing that is `#app`, which can scroll under a
  // deploy or root card, and a pan it takes ends the pointer and snaps the
  // knob back. The operator, on device: "I slide towards the right, and
  // sometimes, the slider returns to the left without moving to the next
  // step." The label is left alone, so the page still scrolls from there.
  it('keeps a touch on the knob from scrolling, and leaves the track alone', () => {
    const t = track(() => {});
    for (const type of ['touchstart', 'touchmove']) {
      const onKnob = new Event(type, { bubbles: true, cancelable: true });
      knobOf(t).dispatchEvent(onKnob);
      expect(onKnob.defaultPrevented, `${type} on the knob`).toBe(true);
      const onLabel = new Event(type, { bubbles: true, cancelable: true });
      (t.querySelector('.slider-label') as HTMLElement).dispatchEvent(onLabel);
      expect(onLabel.defaultPrevented, `${type} on the label`).toBe(false);
    }
  });
});

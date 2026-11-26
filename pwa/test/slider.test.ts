// @vitest-environment jsdom
// Stop ends a resident mid-work and Send writes a possibly half-typed line
// into a working harness's stdin. Neither can be retracted, so test that a
// tap cannot trigger them and a deliberate slide can.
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
  // Include the browser's synthetic click after press and release to detect
  // accidental click listeners, not only pointer listeners.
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

  // Show armed state before release so the operator can tell whether the
  // drag reached the confirmation threshold.
  it('says it is armed while the knob is held past the threshold', () => {
    const t = track(() => {});
    slide(t, 1, false);
    expect(t.getAttribute('data-slider')).toBe('armed');
    cancel(t);
  });

  // Dragging moves the finger off the 44px knob. Without capture or its
  // fallback, knob listeners lose move/release events and cannot confirm.
  // Force a real `NotFoundError` from `setPointerCapture` to exercise only
  // the document-level fallback.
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

    expect(refusals).toBe(1);
    expect(fired).toHaveBeenCalledTimes(1);
    t.remove();
    elsewhere.remove();
  });

  // Remove document listeners when the gesture ends so later page gestures
  // cannot trigger this control.
  it('stops listening to the document once the gesture is over', () => {
    const fired = vi.fn();
    const t = track(fired);
    document.body.appendChild(t);
    const elsewhere = document.createElement('div');
    document.body.appendChild(elsewhere);
    slideOffTheKnob(t, elsewhere, 1);
    expect(fired).toHaveBeenCalledTimes(1);

    // Document-level move/release without a knob press must not confirm.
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

  // An overlapping event path or late capture release can duplicate release.
  // One press must still confirm only once.
  it('cannot be fired twice by one gesture', () => {
    const fired = vi.fn();
    const t = track(fired);
    slide(t, 1);
    strayRelease(t);
    expect(fired).toHaveBeenCalledTimes(1);
  });

  // A percentage in `translateX()` uses the knob's width, not the track's.
  // Using it would move a 44px knob only 44px while the fill spans the track.
  it('carries the knob the whole span of the track, not its own width', () => {
    const t = track(() => {});
    const knob = knobOf(t);
    Object.defineProperty(knob, 'offsetWidth', { value: 44, configurable: true });
    const span = TRACK_WIDTH - 44 - KNOB_INSET * 2;
    // Inspect while held because release resets the knob position.
    slide(t, 1, false);
    expect(knob.style.transform).toBe(`translateX(${span}px)`);
    expect(knob.style.transform).not.toContain('%');
    cancel(t);
  });

  // Initialise resting styles at construction so the first interaction
  // does not change the control's subsequent idle appearance.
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

  // Provide a keyboard activation path for accessibility, but apply the same
  // disabled state as pointer activation.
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

  // Match native buttons: Space activates on release so moving focus away
  // while the key is held can cancel activation.
  it('acts on Enter down and on Space up, the way a button does', () => {
    const fired = vi.fn();
    const t = track(fired);

    key(t, 'keydown', ' ');
    expect(fired).not.toHaveBeenCalled();
    key(t, 'keyup', ' ');
    expect(fired).toHaveBeenCalledTimes(1);

    key(t, 'keydown', 'Enter');
    expect(fired).toHaveBeenCalledTimes(2);
    key(t, 'keyup', 'Enter');
    expect(fired).toHaveBeenCalledTimes(2);
  });

  it('says what it does, for anyone listening rather than looking', () => {
    const t = track(() => {});
    expect(t.getAttribute('role')).toBe('button');
    expect(t.getAttribute('aria-label')).toContain('Send');
  });

  // An aria-label overrides descendant text. Reference the caption with
  // `aria-describedby` so a screen reader also announces that pick-up is possible.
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

  // On a phone, sliding right sometimes returned the slider to the left without
  // advancing. A completed slide must advance to the next step.
  // Scrolling `#app` during a knob drag cancels the pointer and resets the
  // slider. This caused slides to return left without advancing on device.
  // Prevent touch scrolling on the knob while allowing it from the label.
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

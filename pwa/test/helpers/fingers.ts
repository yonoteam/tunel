/** Fingers on `target`: each call dispatches one pointer event there.
 *
 *  jsdom has no PointerEvent: a mouse event carrying a pointer id, and
 *  whether it is the touch's first finger, stands in. */
export function fingersOn(target: EventTarget) {
  return (type: string, id: number, x: number, y = 0, primary = false): void => {
    const event = new MouseEvent(type, { bubbles: true, clientX: x, clientY: y });
    Object.defineProperty(event, 'pointerId', { value: id });
    Object.defineProperty(event, 'isPrimary', { value: primary });
    target.dispatchEvent(event);
  };
}

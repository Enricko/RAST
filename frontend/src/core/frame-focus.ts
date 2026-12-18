// A click inside a frame (VS Code, phpMyAdmin, an app's web page, a mail
// message) stays in the frame: the desktop sees no pointerdown, only its own
// page losing the focus to that frame, and nothing at all when the focus goes
// on from one frame to another. This follows which frame has the focus and
// says when it changes, so the window manager brings that frame's window
// forward, as a click on a window's own content does.

/** What it needs of the page: `window` and `document` in a browser. */
export interface FocusPage {
  addEventListener(type: "blur" | "focus", listener: () => void): void;
  removeEventListener(type: "blur" | "focus", listener: () => void): void;
  setInterval(handler: () => void, ms: number): number;
  clearInterval(id: number): void;
  setTimeout(handler: () => void, ms: number): number;
  /** `document.activeElement`. */
  activeElement(): unknown;
}

/**
 * How often the focused frame is looked at while the page itself has no
 * focus: a move from one frame to another, or from another program straight
 * into a frame, fires nothing on the page.
 */
export const FRAME_FOCUS_POLL_MS = 250;

/**
 * Call `onFrame` with the frame that takes the focus, once each time another
 * one takes it. `frameOf` says which frame an active element is (`null`: none).
 * Returns the function that stops following.
 */
export function followFrameFocus<F>(
  page: FocusPage,
  frameOf: (active: unknown) => F | null,
  onFrame: (frame: F) => void,
): () => void {
  let last: F | null = null;
  let poll: number | undefined;
  const look = (): void => {
    const frame = frameOf(page.activeElement());
    if (frame === null) {
      last = null;
      return;
    }
    if (frame === last) return;
    last = frame;
    onFrame(frame);
  };
  const stop = (): void => {
    if (poll === undefined) return;
    page.clearInterval(poll);
    poll = undefined;
  };
  const onBlur = (): void => {
    // The frame is the active element once the blur is over.
    page.setTimeout(look, 0);
    if (poll === undefined) poll = page.setInterval(look, FRAME_FOCUS_POLL_MS);
  };
  const onFocus = (): void => {
    // The page has the focus back: a click on a window's own content, which
    // brings it forward by itself. The next frame counts again.
    stop();
    last = null;
  };
  page.addEventListener("blur", onBlur);
  page.addEventListener("focus", onFocus);
  return () => {
    stop();
    page.removeEventListener("blur", onBlur);
    page.removeEventListener("focus", onFocus);
  };
}

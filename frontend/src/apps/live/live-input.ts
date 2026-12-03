// The person's clicks and keys in a live window, for the app's window on
// the server (the stream's `status.input`, a path of its own service): the
// person edits in it too. Events are read from the browser's, in the
// picture's pixels, and sent in order, a batch at a time; pointer moves
// fold into the move before them while a batch is on its way.

/** One thing the person did, as the stream's service takes it. */
export type LiveInput =
  | { t: "down" | "up" | "move"; x: number; y: number; b: LiveButton; n: number; m: number }
  | { t: "wheel"; x: number; y: number; dx: number; dy: number; m: number }
  | { t: "kd" | "ku"; key: string; code: string; kc: number; m: number; text?: string }
  | { t: "paste"; text: string };

export type LiveButton = "left" | "middle" | "right" | "none";

/** Events in one request at most (RAST AI takes 300). */
export const MAX_BATCH = 300;
/** Characters one paste types (RAST AI types them key by key). */
export const MAX_PASTE = 5000;

interface Modifiers {
  altKey: boolean;
  ctrlKey: boolean;
  metaKey: boolean;
  shiftKey: boolean;
}

interface KeyLike extends Modifiers {
  key: string;
  code: string;
  keyCode: number;
  isComposing?: boolean;
}

/** Whether this computer is a Mac (its Command key is the app's Ctrl). */
export function onMac(platform: string): boolean {
  return /Mac|iPhone|iPad|iPod/.test(platform);
}

/**
 * Chrome's modifier bits (Alt 1, Ctrl 2, Meta 4, Shift 8). The app runs on
 * the server (Linux), where its shortcuts take Ctrl: a Mac's Command is
 * Ctrl there.
 */
export function modifiers(event: Modifiers, mac: boolean): number {
  let bits = 0;
  if (event.altKey) bits |= 1;
  if (event.ctrlKey || (mac && event.metaKey)) bits |= 2;
  if (event.metaKey && !mac) bits |= 4;
  if (event.shiftKey) bits |= 8;
  return bits;
}

export function buttonOf(button: number): LiveButton {
  return button === 1 ? "middle" : button === 2 ? "right" : "left";
}

/**
 * A point of the stage (in its own pixels) in the picture's pixels, or
 * null outside the picture (`rect`: where the picture shows in the stage).
 */
export function toPicture(
  px: number,
  py: number,
  rect: { x: number; y: number; w: number; h: number },
  size: { w: number; h: number },
): { x: number; y: number } | null {
  if (rect.w <= 0 || rect.h <= 0) return null;
  const x = ((px - rect.x) * size.w) / rect.w;
  const y = ((py - rect.y) * size.h) / rect.h;
  if (!Number.isFinite(x) || !Number.isFinite(y) || x < 0 || y < 0 || x > size.w || y > size.h) return null;
  return { x: Math.round(x * 10) / 10, y: Math.round(y * 10) / 10 };
}

/** A key going down (`kd`) or up (`ku`), or null for keys an input method is composing. */
export function keyInput(kind: "kd" | "ku", event: KeyLike, mac: boolean): LiveInput | null {
  if (event.isComposing || event.keyCode === 229) return null;
  if (!event.key || [...event.key].length > 32 || /\p{Cc}/u.test(event.key)) return null;
  const m = modifiers(event, mac);
  const input: LiveInput = { t: kind, key: event.key, code: event.code.slice(0, 32), kc: event.keyCode & 255, m };
  // A key that types a character types it (Ctrl and Command keys type nothing).
  if (kind === "kd" && [...event.key].length === 1 && (m & 0b110) === 0) input.text = event.key;
  return input;
}

/** Ctrl+V (Command+V on a Mac): the page's own paste reads the text. */
export function isPasteKey(event: KeyLike, mac: boolean): boolean {
  return (mac ? event.metaKey : event.ctrlKey) && !event.altKey && event.key.toLowerCase() === "v";
}

/** A wheel turn in pixels (lines and pages turned into pixels). */
export function wheelPixels(delta: number, mode: number): number {
  const pixels = mode === 1 ? delta * 40 : mode === 2 ? delta * 800 : delta;
  return Math.max(-10_000, Math.min(10_000, Math.round(pixels)));
}

/** Text to paste, with plain line breaks, and whether it was cut to [`MAX_PASTE`]. */
export function pasteText(text: string): { text: string; cut: boolean } {
  const plain = text.replace(/\r\n?/g, "\n");
  const chars = [...plain];
  return chars.length > MAX_PASTE ? { text: chars.slice(0, MAX_PASTE).join(""), cut: true } : { text: plain, cut: false };
}

/** Add `next` to the waiting events: a move replaces the move just before it, wheel turns add up. */
export function enqueue(queue: LiveInput[], next: LiveInput): void {
  const last = queue.at(-1);
  if (next.t === "move" && last?.t === "move" && last.b === next.b && last.m === next.m) {
    queue[queue.length - 1] = next;
    return;
  }
  if (next.t === "wheel" && last?.t === "wheel" && last.m === next.m) {
    queue[queue.length - 1] = {
      ...next,
      dx: Math.max(-10_000, Math.min(10_000, last.dx + next.dx)),
      dy: Math.max(-10_000, Math.min(10_000, last.dy + next.dy)),
    };
    return;
  }
  queue.push(next);
}

/** Sends the person's events in order, one request at a time. */
export class LiveSender {
  private queue: LiveInput[] = [];
  private sending = false;

  constructor(
    private readonly send: (events: LiveInput[]) => Promise<void>,
    private readonly failed: (error: unknown) => void,
  ) {}

  push(event: LiveInput): void {
    enqueue(this.queue, event);
    void this.flush();
  }

  /** Events waiting to be sent. */
  get waiting(): number {
    return this.queue.length;
  }

  /** Drop what waits (the window closed). */
  clear(): void {
    this.queue = [];
  }

  private async flush(): Promise<void> {
    if (this.sending) return;
    this.sending = true;
    try {
      while (this.queue.length) {
        const batch = this.queue.splice(0, MAX_BATCH);
        try {
          await this.send(batch);
        } catch (error) {
          // What came after it builds on it: drop that too.
          this.queue = [];
          this.failed(error);
        }
      }
    } finally {
      this.sending = false;
    }
  }
}

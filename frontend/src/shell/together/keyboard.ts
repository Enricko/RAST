// The keyboard stays with what somebody works in here.
//
// An app that opens takes the focus: a new document's text, a shell, a
// search field. When somebody on another screen opened it, the next keys
// typed here would go there. So while others look at this desktop, windows
// behind the one in front take no focus (`inert`) until the pointer is over
// them or they come forward. A page in a frame there (VS Code) may take it
// all the same: it goes back at once.
//
// A finger is over nothing before it taps, and a tap goes past what is
// `inert`. So for fingers the focus alone is watched, and goes back. Only a
// page in a frame that says nothing of a finger in it stays `inert`: the
// first tap there brings its window forward.

export interface KeyboardHost {
  /** The layer of the windows. */
  windows: HTMLElement;
  /** The open windows: each one's id and the part its app is in. */
  contents(): Iterable<readonly [id: string, content: HTMLElement]>;
  /** The window in front. */
  front(): string | null;
}

/** Whether keys typed now go to `el`: a field, or a page in a frame. */
function typedInto(el: Element | null): boolean {
  return el !== null && el.matches("input, textarea, select, iframe, [contenteditable]");
}

/** A frame in it is of another origin: what somebody does there is not heard of here. */
function hasDeafFrame(content: HTMLElement): boolean {
  return [...content.querySelectorAll("iframe")].some((frame) => frame.contentDocument === null);
}

export class Keyboard {
  private running = false;
  private over: Node | null = null;
  /** Somebody uses a finger here, and no mouse. */
  private touch = false;
  /** What had the focus last, in a window that may. */
  private last: HTMLElement | null = null;
  /** The windows that take no focus now. */
  private readonly quiet = new Set<HTMLElement>();
  /** The frame of one of them whose page took it all the same: it goes back in a moment. */
  private due: HTMLElement | null = null;

  constructor(private readonly host: KeyboardHost) {}

  start(): void {
    if (this.running) return;
    this.running = true;
    this.touch = window.matchMedia?.("(pointer: coarse)").matches ?? false;
    for (const type of ["pointerover", "dragenter"]) document.addEventListener(type, this.onOver, { capture: true, passive: true });
    document.documentElement.addEventListener("pointerleave", this.onLeave);
    document.addEventListener("focusin", this.onFocus);
    this.last = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    this.look();
  }

  stop(): void {
    if (!this.running) return;
    this.running = false;
    for (const type of ["pointerover", "dragenter"]) document.removeEventListener(type, this.onOver, true);
    document.documentElement.removeEventListener("pointerleave", this.onLeave);
    document.removeEventListener("focusin", this.onFocus);
    this.over = null;
    this.last = null;
    this.due = null;
    for (const content of this.quiet) content.inert = false;
    this.quiet.clear();
  }

  /** Somebody pressed in the page of a frame: the focus it takes next is meant. */
  pressed(frame: HTMLElement): void {
    if (!this.running) return;
    this.over = frame;
    if (this.due === frame) this.due = null;
    this.look();
  }

  /** The page in a frame took the focus: false when it was not its turn. */
  took(frame: HTMLElement): boolean {
    if (this.running && (frame === this.due || this.isQuiet(frame))) {
      // Not at once: the browser is about to send the keys there, and would.
      if (!this.due) window.setTimeout(this.goesBack, 0);
      this.due = frame;
      return false;
    }
    this.last = frame;
    return true;
  }

  private readonly goesBack = (): void => {
    const { due } = this;
    this.due = null;
    if (due && document.activeElement === due) this.giveBack();
  };

  private isQuiet(el: Element): boolean {
    return [...this.quiet].some((content) => content.contains(el));
  }

  /** The focus goes back to where it was. */
  private giveBack(): void {
    const front = this.host.front();
    const window = [...this.host.contents()].find(([id]) => id === front)?.[1].parentElement;
    const last = this.last?.isConnected && !this.isQuiet(this.last) ? this.last : null;
    for (const to of [last, window]) {
      to?.focus({ preventScroll: true });
      // (The page itself takes no focus, nor does a field that is closed now.)
      if (to && document.activeElement === to) return;
    }
    if (document.activeElement instanceof HTMLElement) document.activeElement.blur();
  }

  /** Another window is in front, one opened or closed, or the focus moved. */
  readonly look = (): void => {
    if (!this.running) return;
    if (document.activeElement instanceof HTMLIFrameElement) this.took(document.activeElement);
    const active = document.activeElement === this.due ? null : document.activeElement;
    // Typing in the start menu or a panel: every window is behind it.
    const elsewhere = typedInto(active) && !this.host.windows.contains(active);
    const front = elsewhere ? null : this.host.front();
    const open = new Set<HTMLElement>();
    for (const [id, content] of this.host.contents()) {
      open.add(content);
      // (Never the one with the focus, unless it gives it back: it would lose it.)
      const quiet = id !== front && !content.contains(active) && !(this.over && content.parentElement?.contains(this.over));
      if (quiet) this.quiet.add(content);
      else this.quiet.delete(content);
      const inert = quiet && (!this.touch || hasDeafFrame(content));
      if (content.inert !== inert) content.inert = inert;
    }
    for (const content of this.quiet) if (!open.has(content)) this.quiet.delete(content);
  };

  private readonly onFocus = (event: FocusEvent): void => {
    if (event.target instanceof HTMLElement) {
      if (this.isQuiet(event.target)) {
        this.giveBack();
        return;
      }
      this.last = event.target;
    }
    this.look();
  };

  private readonly onOver = (event: Event): void => {
    const target = event.target as Node | null;
    const before = this.over;
    this.over = target;
    const touch = event instanceof PointerEvent ? event.pointerType !== "mouse" : this.touch;
    // Only a pointer that comes to another window changes anything.
    if (touch === this.touch && before && target && this.windowOf(before) === this.windowOf(target)) return;
    this.touch = touch;
    this.look();
  };

  private readonly onLeave = (): void => {
    this.over = null;
    this.look();
  };

  private windowOf(node: Node): Node | null {
    let at: Node | null = node;
    while (at && at.parentNode !== this.host.windows) at = at.parentNode;
    return at;
  }
}

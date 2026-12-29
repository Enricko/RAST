// The keyboard stays with what somebody works in here.
//
// An app that opens takes the focus: a new document's text, a shell, a
// search field. When somebody on another screen opened it, the next keys
// typed here would go there. So while others look at this desktop, windows
// behind the one in front take no focus (`inert`) until the pointer is over
// them or they come forward. A page in a frame there (VS Code) may take it
// all the same: it goes back at once.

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

export class Keyboard {
  private running = false;
  private over: Node | null = null;
  /** What had the focus last, in a window that may. */
  private last: HTMLElement | null = null;
  private readonly quiet = new Set<HTMLElement>();

  constructor(private readonly host: KeyboardHost) {}

  start(): void {
    if (this.running) return;
    this.running = true;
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
    for (const content of this.quiet) content.inert = false;
    this.quiet.clear();
  }

  /** The page in a frame took the focus: false when it was not its turn. */
  took(frame: HTMLElement): boolean {
    if (this.running && [...this.quiet].some((content) => content.contains(frame))) {
      const front = this.host.front();
      const window = [...this.host.contents()].find(([id]) => id === front)?.[1].parentElement;
      (this.last?.isConnected ? this.last : window)?.focus({ preventScroll: true });
      return false;
    }
    this.last = frame;
    return true;
  }

  /** Another window is in front, one opened or closed, or the focus moved. */
  readonly look = (): void => {
    if (!this.running) return;
    if (document.activeElement instanceof HTMLIFrameElement) this.took(document.activeElement);
    const active = document.activeElement;
    // Typing in the start menu or a panel: every window is behind it.
    const elsewhere = typedInto(active) && !this.host.windows.contains(active);
    const front = elsewhere ? null : this.host.front();
    const open = new Set<HTMLElement>();
    for (const [id, content] of this.host.contents()) {
      open.add(content);
      // (Never the one with the focus: it would lose it.)
      const inert = id !== front && !content.contains(active) && !(this.over && content.parentElement?.contains(this.over));
      if (inert === this.quiet.has(content)) continue;
      content.inert = inert;
      if (inert) this.quiet.add(content);
      else this.quiet.delete(content);
    }
    for (const content of this.quiet) if (!open.has(content)) this.quiet.delete(content);
  };

  private readonly onFocus = (event: FocusEvent): void => {
    if (event.target instanceof HTMLElement) this.last = event.target;
    this.look();
  };

  private readonly onOver = (event: Event): void => {
    const target = event.target as Node | null;
    const before = this.over;
    this.over = target;
    // Only a pointer that comes to another window changes anything.
    if (before && target && this.windowOf(before) === this.windowOf(target)) return;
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

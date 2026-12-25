// Files pasted or dropped on VS Code's terminals (see terminal-paste.ts), and
// what programs in them copy (see terminal-copy.ts).
// VS Code's page is RAST's own address, so the window listens inside it,
// before VS Code: its own paste reads text only, and in a browser a file
// dropped from the computer has no path for its terminal to type.
//
// * The paste keys (Cmd+V, Ctrl+Shift+V, Ctrl+V on Windows) let the browser
//   paste: files are typed as paths, text goes to the terminal as before.
// * Plain Ctrl+V types a copied picture's path, else it is ^V.
// * Files dropped on a terminal, from the computer or from File Station,
//   are typed as their paths; files from File Station dropped on the
//   editor open there.
// * What a program copies (Claude Code, when a selection ends) reaches the
//   computer's clipboard: VS Code in a browser only remembers it itself.
//
// Paths are typed through xterm's own paste, so a program that asked for
// bracketed paste (Claude Code, the shell) gets them as one paste.

import type { AppContext } from "./app";
import { detectPlatform, type Platform } from "./os-key";
import { TerminalCopies, type CopyingTerminal } from "./terminal-copy";
import { carries, codePath, pasteKey, rastPathsOf, RAST_FILES_TYPE, TerminalPaste } from "./terminal-paste";

/** Drag types VS Code fills itself (its Explorer, its editors): VS Code handles those drops. */
const VSCODE_DRAGS = ["ResourceURLs", "CodeFiles", "CodeEditors"];

/** The terminal (xterm's element) an event happened in, if any. */
export function terminalOf(target: EventTarget | null): HTMLElement | null {
  const node = target as Element | null;
  if (!node || typeof node.closest !== "function") return null;
  const found = node.closest(".xterm, .terminal-wrapper, .terminal-drop-overlay");
  if (!found) return null;
  if (found.classList.contains("xterm")) return found as HTMLElement;
  const wrapper = found.closest(".terminal-wrapper") ?? found.parentElement;
  return wrapper?.querySelector<HTMLElement>(".xterm") ?? null;
}

function vscodeDrag(data: DataTransfer | null): boolean {
  return VSCODE_DRAGS.some((type) => carries(data, type));
}

interface CodeTerminalsOptions {
  /** The account's name: its home folder is /home/<name> in VS Code. */
  username: () => string;
  /** Open RAST files in this VS Code (files dropped on its editor). */
  openFiles?: (paths: string[]) => void;
  platform?: Platform;
}

/**
 * Follow the terminals of the VS Code page in `frame`, from now on and after
 * each reload of the frame. Returns the function that stops it.
 */
export function followCodeTerminals(ctx: Pick<AppContext, "api" | "toast">, frame: HTMLIFrameElement, options: CodeTerminalsOptions): () => void {
  const platform = options.platform ?? detectPlatform();
  let current: HTMLElement | null = null;
  /** Events this sends into the page itself, which it lets through. */
  let typing = false;
  let page: Window | null = null;
  const detach: Array<() => void> = [];

  const files = new TerminalPaste(
    ctx.api,
    ctx.toast,
    {
      type(text) {
        const area = textArea();
        if (!area || !page) return;
        area.focus();
        const data = new (page as typeof window).DataTransfer();
        data.setData("text/plain", text);
        send(area, new (page as typeof window).ClipboardEvent("paste", { clipboardData: data, bubbles: true, cancelable: true }));
      },
      sendCtrlV() {
        const area = textArea();
        if (!area || !page) return;
        // xterm reads the key's code; a made event has it only when given.
        const init = { key: "v", code: "KeyV", ctrlKey: true, keyCode: 86, which: 86, bubbles: true, cancelable: true };
        const key = new (page as typeof window).KeyboardEvent("keydown", init);
        if (key.keyCode !== 86) {
          Object.defineProperty(key, "keyCode", { get: () => 86 });
          Object.defineProperty(key, "which", { get: () => 86 });
        }
        send(area, key);
      },
      async shellPaths(paths) {
        const name = options.username();
        return paths.map((path) => (name ? codePath(path, name) : null));
      },
      outOfReach: "VS Code's terminals got the paths in your home folder and shared folders.",
    },
    platform,
    () => page?.navigator.clipboard,
  );

  const copies = new TerminalCopies(
    async (text) => {
      try {
        // The page's own: the browser asks for the focus to be in it.
        await page!.navigator.clipboard.writeText(text);
        return true;
      } catch {
        return false;
      }
    },
    () => ctx.toast.error("The browser kept the clipboard closed: allow it for this page, then copy again."),
  );

  /** A key or the mouse in VS Code: the terminal it was in may copy now. */
  const onAct = (event: Event): void => {
    copies.act();
    const wrapper = terminalOf(event.target)?.closest<HTMLElement & { xterm?: CopyingTerminal }>(".terminal-wrapper");
    // VS Code leaves its xterm there (for its own tests).
    if (wrapper?.xterm?.parser) copies.take(wrapper.xterm);
  };

  function textArea(): HTMLTextAreaElement | null {
    const doc = page?.document;
    if (!doc) return null;
    const inCurrent = current?.isConnected ? current.querySelector<HTMLTextAreaElement>("textarea.xterm-helper-textarea") : null;
    if (inCurrent) return inCurrent;
    const active = doc.activeElement;
    return active instanceof (page as typeof window).HTMLTextAreaElement && active.classList.contains("xterm-helper-textarea") ? active : null;
  }

  function send(target: EventTarget, event: Event): void {
    typing = true;
    try {
      target.dispatchEvent(event);
    } finally {
      typing = false;
    }
  }

  const onKey = (event: KeyboardEvent): void => {
    if (typing) return;
    const terminal = terminalOf(event.target);
    if (!terminal) return;
    const key = pasteKey(event, platform, true);
    if (!key) return;
    current = terminal;
    // Neither VS Code's paste (text only) nor xterm's ^V: decided here.
    event.stopImmediatePropagation();
    if (key === "ctrl-v") {
      // On a Mac it is not the paste key: the clipboard is read.
      if (platform === "mac") event.preventDefault();
      files.ctrlV();
    }
    // "paste": the browser pastes; the paste event comes below.
  };

  const onPaste = (event: ClipboardEvent): void => {
    if (typing) return;
    const terminal = terminalOf(event.target);
    if (!terminal) return;
    current = terminal;
    if (files.paste(event)) event.stopImmediatePropagation();
  };

  /** Files from File Station dropped on VS Code's editor: they open in it. */
  const onEditor = (event: DragEvent): boolean => {
    if (!options.openFiles || !carries(event.dataTransfer, RAST_FILES_TYPE)) return false;
    const node = event.target as Element | null;
    return Boolean(node && typeof node.closest === "function" && node.closest(".part.editor"));
  };

  const onDragOver = (event: DragEvent): void => {
    const data = event.dataTransfer;
    if (!data || vscodeDrag(data)) return;
    if (terminalOf(event.target) ? files.accepts(data) : onEditor(event)) {
      event.preventDefault();
      // VS Code's editor would take the paths as text.
      if (!terminalOf(event.target)) event.stopImmediatePropagation();
      data.dropEffect = "copy";
    }
  };

  const onDrop = (event: DragEvent): void => {
    const data = event.dataTransfer;
    if (!data || vscodeDrag(data)) return;
    const terminal = terminalOf(event.target);
    if (terminal && files.accepts(data)) {
      current = terminal;
      // VS Code's own handler still runs: it takes its drop overlay away.
      files.drop(event);
      return;
    }
    if (!terminal && onEditor(event)) {
      event.preventDefault();
      event.stopImmediatePropagation();
      const paths = rastPathsOf(data);
      if (paths.length) options.openFiles?.(paths);
    }
  };

  function attach(): void {
    let next: Window | null = null;
    try {
      next = frame.contentWindow;
      // Only RAST's own page (VS Code) is followed.
      if (!next || !next.document || next.location.origin !== window.location.origin) return;
    } catch {
      return;
    }
    if (next === page) return;
    release();
    page = next;
    current = null;
    const on = <K extends keyof WindowEventMap>(type: K, listener: (event: WindowEventMap[K]) => void): void => {
      next.addEventListener(type, listener, true);
      detach.push(() => next.removeEventListener(type, listener, true));
    };
    for (const type of ["keydown", "mousedown", "mouseup"] as const) on(type, onAct);
    on("keydown", onKey);
    on("paste", onPaste);
    on("dragover", onDragOver);
    on("drop", onDrop);
  }

  function release(): void {
    for (const undo of detach.splice(0)) undo();
    page = null;
  }

  frame.addEventListener("load", attach);
  attach();
  return () => {
    frame.removeEventListener("load", attach);
    files.dispose();
    release();
  };
}

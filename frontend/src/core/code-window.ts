// RAST's part of the VS Code window (App Center package `code-server`, app
// `vscode`). The package shows the account's own code-server in a frame at
// /code/, RAST's own address; RAST adds here what belongs to the desktop:
//
// * the folder open in VS Code is the window's place, also after the person
//   opened another one inside it, so a reload, the next sign-in or another
//   device comes back to it;
// * administrators get a "Keep running" switch in the title bar: their
//   code-server, and what runs in its terminals, goes on when no window is
//   open (`POST /api/code/keep`);
// * files pasted or dropped on its terminals are typed as their paths, and
//   files from File Station dropped on its editor open there
//   (code-terminals.ts).

import type { AppContext } from "./app";
import { followCodeTerminals } from "./code-terminals";
import { switchControl } from "./components";
import { errorMessage } from "./ui";

/** The package and app this is for. */
export const CODE_PACKAGE = "code-server";
export const CODE_APP = "vscode";

const FRAME = "iframe.vsc-frame";
/** How often the frame's address is looked at: VS Code may change it without a load. */
const FOLLOW_MS = 2_000;

interface CodeStatus {
  canKeepRunning?: boolean;
  keepRunning?: boolean;
}

/**
 * The folder a VS Code address (`/code/?folder=/home/<name>/…`) shows, as a
 * RAST path (`/` is the home folder). Null for anything else: no folder, a
 * workspace file, or a folder outside the person's home.
 */
export function folderOfAddress(address: string): string | null {
  let url: URL;
  try {
    url = new URL(address);
  } catch {
    return null;
  }
  if (url.pathname !== "/code/") return null;
  const parts = (url.searchParams.get("folder") ?? "").split("/").filter((part) => part !== "");
  if (parts.length < 2 || parts[0] !== "home" || parts.some((part) => part === "." || part === "..")) return null;
  return `/${parts.slice(2).join("/")}`;
}

/** Add RAST's part to a VS Code window that was mounted; undone when it closes. */
export function attachCodeWindow(ctx: AppContext): void {
  let closed = false;

  // Its terminals take pasted and dropped files (the frame may come later).
  let followed: HTMLIFrameElement | null = null;
  let stopTerminals: (() => void) | null = null;
  const followTerminals = (frame: HTMLIFrameElement | null): void => {
    if (!frame || frame === followed) return;
    stopTerminals?.();
    followed = frame;
    stopTerminals = followCodeTerminals(ctx, frame, {
      username: () => ctx.store.get().user?.username ?? "",
      openFiles: (paths) => void openFiles(paths),
    });
  };

  /** Files dropped on VS Code's editor open in it; folders stay where they are. */
  async function openFiles(paths: string[]): Promise<void> {
    for (const path of paths.slice(0, 20)) {
      try {
        const entry = await ctx.api.get<{ kind?: string }>(`/api/files/stat?path=${encodeURIComponent(path)}`);
        if (closed) return;
        if (entry.kind === "dir") ctx.toast.info("Folders open with File > Open Folder; drop them on a terminal to type their path.");
        else ctx.openApp(CODE_APP, { path });
      } catch (error) {
        if (closed) return;
        ctx.toast.error(errorMessage(error));
      }
    }
  }

  // The folder VS Code shows is where the window is.
  let remembered: string | null = null;
  const follow = (): void => {
    const frame = ctx.root.querySelector<HTMLIFrameElement>(FRAME);
    followTerminals(frame);
    let address = "";
    try {
      address = frame?.contentWindow?.location.href ?? "";
    } catch {
      return; // Shows something that is not RAST's.
    }
    const folder = folderOfAddress(address);
    if (folder === null || folder === remembered) return;
    remembered = folder;
    ctx.saveState({ root: folder });
  };
  const timer = setInterval(follow, FOLLOW_MS);

  const keep = switchControl({
    label: "Keep running",
    onChange: (on) => void set(on),
  });
  keep.el.title =
    "VS Code and what runs in its terminals go on also when this window is closed. Off: they go on while this window is open (also when the browser is closed) and stop once it is closed.";

  async function set(on: boolean): Promise<void> {
    keep.input.disabled = true;
    try {
      await ctx.api.post("/api/code/keep", { on });
      if (closed) return;
      ctx.toast.success(
        on
          ? "VS Code keeps running when you close it"
          : "VS Code stops once its window is closed",
      );
    } catch (error) {
      if (closed) return;
      keep.setChecked(!on);
      ctx.toast.error(errorMessage(error));
    } finally {
      keep.input.disabled = false;
    }
  }

  async function refresh(): Promise<void> {
    try {
      const status = await ctx.api.get<CodeStatus>("/api/code/status");
      if (closed) return;
      keep.setChecked(status.keepRunning === true);
      ctx.window.setTitleTools?.(status.canKeepRunning === true ? keep.el : null);
    } catch {
      // The window works without the switch.
    }
  }
  const unsubscribe = ctx.events.on("code.changed", () => void refresh());
  void refresh();

  followTerminals(ctx.root.querySelector<HTMLIFrameElement>(FRAME));

  ctx.onDispose(() => {
    closed = true;
    stopTerminals?.();
    clearInterval(timer);
    unsubscribe();
    ctx.window.setTitleTools?.(null);
  });
}

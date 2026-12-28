// Notepad as the desktop knows it; the window's code loads when it opens.

import type { AppDefinition } from "../../core/app";
import { loadPart } from "../../core/parts";
import { NOTEPAD_OPENS } from "./kinds";

export const NOTEPAD_ID = "notepad";

export const notepadApp: AppDefinition = {
  id: NOTEPAD_ID,
  name: "Notepad",
  icon: "edit",
  description: "Read and change text files: notes, settings, logs and code",
  singleton: true,
  defaultSize: { w: 880, h: 600 },
  minSize: { w: 340, h: 260 },
  // Files that read as text; File Station also offers Notepad for files it
  // knows nothing about (hosts, Dockerfile, LICENSE), see `maybeText`.
  opens: NOTEPAD_OPENS,
  // It reads and writes with File Station's API: open to whoever may open
  // File Station.
  accessOf: "files",
  async mount(ctx) {
    const { mountNotepad } = await loadPart(() => import("./index"));
    return mountNotepad(ctx);
  },
};

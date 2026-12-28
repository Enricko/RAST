// Backup Center as the desktop knows it; the window's code loads when it opens.

import type { AppDefinition } from "../../core/app";
import { loadPart } from "../../core/parts";
import { BACKUP_WIDGETS } from "./widgets";

export const backupApp: AppDefinition = {
  id: "backup",
  name: "Backup Center",
  icon: "backup",
  description: "Back up and restore RAST configuration and data",
  adminOnly: true,
  singleton: true,
  defaultSize: { w: 1020, h: 680 },
  minSize: { w: 380, h: 320 },
  widgets: BACKUP_WIDGETS,
  async mount(ctx) {
    const { mountBackup } = await loadPart(() => import("./index"));
    return mountBackup(ctx);
  },
};

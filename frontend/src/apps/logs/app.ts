// Activity Logs as the desktop knows it; the window's code loads when it opens.

import type { AppDefinition } from "../../core/app";
import { loadPart } from "../../core/parts";

export const logsApp: AppDefinition = {
  id: "logs",
  name: "Activity Logs",
  icon: "logs",
  description: "Audit trail of sign-ins, file operations and administrative actions",
  singleton: true,
  defaultSize: { w: 1080, h: 680 },
  minSize: { w: 420, h: 360 },
  async mount(ctx) {
    const { openLogs } = await loadPart(() => import("./index"));
    return openLogs(ctx);
  },
};

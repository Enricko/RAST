// Resource Monitor as the desktop knows it; the window's code loads when it opens.

import type { AppContext, AppDefinition } from "../../core/app";
import { fromPart } from "../../core/parts";
import { MONITOR_WIDGETS } from "./widgets";

export const monitorApp: AppDefinition = {
  id: "monitor",
  name: "Resource Monitor",
  icon: "monitor",
  description: "Live CPU, memory, disk and network use, with 30 days of history",
  singleton: true,
  defaultSize: { w: 1080, h: 720 },
  minSize: { w: 380, h: 320 },
  widgets: MONITOR_WIDGETS,
  mount: fromPart(() => import("./index"), (part, ctx: AppContext) => part.mountMonitor(ctx)),
};

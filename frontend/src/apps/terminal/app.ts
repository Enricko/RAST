// Terminal as the desktop knows it; the window's code loads when it opens.

import type { AppContext, AppDefinition } from "../../core/app";
import { fromPart } from "../../core/parts";

export const terminalApp: AppDefinition = {
  id: "terminal",
  name: "Terminal",
  icon: "terminal",
  description: "Shells on this server: root for administrators, a private sandbox for others",
  adminOnly: true,
  singleton: true,
  defaultSize: { w: 920, h: 580 },
  minSize: { w: 420, h: 300 },
  mount: fromPart(() => import("./index"), (part, ctx: AppContext) => part.mountTerminalApp(ctx)),
};
